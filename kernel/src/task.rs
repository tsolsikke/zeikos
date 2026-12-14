//! 協調的マルチタスク（M5-c）。
//!
//! コンテキストスイッチは IRQ スタブの復元経路に載せる（ADR-0019 §2）。
//! `yield` は専用ベクタへのソフトウェア割り込み（`int YIELD_VECTOR`）で、CPU が積む
//! 割り込みスタックフレームと共通スタブが積む 15 本の GPR で、スタック上に完全な
//! `IrqContext` がそろう。[`on_yield`] が次に使う RSP を返し、スタブが
//! `mov rsp, rax` でそれを RSP へ入れるので、RSP の入れ替えだけで切り替わる。
//! レジスタ復元は既存の復元経路と `iretq` がそのまま担う。
//!
//! M5-c は協調的（自発的 yield のみ、プリエンプションなし）で、タスクは 2 本。
//! 決定的に往復するので逐次的に検証できる。
//!
//! # 保存する CPU 状態は RSP ただ 1 つ
//!
//! タスクの状態は「保存された RSP」だけである。その RSP が指す先に、
//! 15 本の GPR と割り込みフレーム（RIP/CS/RFLAGS/RSP/SS）が `IrqContext` の
//! 形で並んでいる。復元は復元経路が行う。
//!
//! **切り替えの試しのワーカー本体（M5-c と M5-d のアセンブリ）は、[`crate::arch::x86_64::worker_bodies`] へ
//! 移した**（2026-09-27。境界の段階の手順 2）。**本体が呼ぶ照合と会計の関数と、共有のバッファはここに残る。**

use core::fmt::Write as _;
mod scheduler;

use core::ptr::addr_of;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use common::addr::VirtAddr;
use common::critical::critical_nesting_depth;
use common::machine::pc::open_direct_serial;
use common::percpu::{PerCpu, MAX_CPUS};

use crate::arch::x86_64::{
    active_kernel_entry_stack_top, build_initial_context, raise_yield_interrupt, timer_ticks,
};

/// ワーカータスクの本数（M5-c は 2 本）。
pub const WORKER_COUNT: usize = 2;

/// タスクの総数。メイン（0）+ ワーカー（`1..=WORKER_COUNT`）+ AP 用アイドル +
/// Ring 3 を同時に走らせる 1 本（末尾）。
///
/// S4-c-2 で 1 つ増えた。担当コアを入れると、AP にとっての「タスク 0」に相当する
/// ものが要る。`pick_next` は実行可能な担当が無いときタスク 0 を返すが、タスク 0 は
/// bootstrap processor の担当である。
///
/// **W1-c-1 でもう 1 つ増えた（末尾）。** **2 本の Ring 3 を同時に走らせるには、
/// メインの他にもう 1 本が要る**（`ring3::USER_TASK_SLOTS` が 2 であることと対になる）。
/// **W1-c-1 では誰も使わない**——**`Uninitialized` のままで、`pick_next` の走査範囲
/// （`1..=WORKER_COUNT`）の外にある。** **既存の添字は動かない**（AP 用アイドルは 3 のまま）。
/// **W1-c-3 で名前を付けた**（`RING3_TASK`）——**スロットを引くのに使い始めたので、
/// `#[allow(dead_code)]` は要らない。**
///
/// **W2-a でもう 1 つ増えた（末尾）。** **BSP 用のアイドルタスクである**（[`BSP_IDLE_TASK`]）
/// ——**待つタスクが出たとき、実行可能な者が居ない間に `hlt` する先が要る**（`ADR-0061` の決定 2）。
/// **W2-a では誰も選ばない**——**`pick_next` の巡回にも落ち先にも入っていない**（[`default_task_for`]
/// は今までどおりメインを返す）。**既存の添字は動かない**（[`RING3_TASK`] は 4 のままである。下の doc）。
///
/// **M3a でスレッドのタスクの池を末尾へ足した（2026-10-13。`ADR-0085` の決定 2）。** [`THREAD_TASKS`] 本で、
/// 添字は [`THREAD_TASK_FIRST`] から末尾まで。**既存の添字は動かない**（BSP 用アイドルは 5 のまま）。**この段では
/// 登録するだけで、`Uninitialized` のまま誰も起こさない**——`clone` の入口を入れる段まで、`pick_next` は選ばない。
///
/// **切り離して走らせるタスクの 2 本目から後は、池の後ろ（末尾）に足す**（2026-11-30。[`DETACHED_TASKS`]）。1 本目は
/// [`RING3_TASK`] のままで、既存の添字は動かない。スロットが 2 なら、切り離しは 1 本で、末尾には何も足さない。
const TASK_COUNT: usize = WORKER_COUNT + 4 + THREAD_TASKS + (DETACHED_TASKS - 1);

/// 切り離して走らせる Ring 3 のタスクの本数（2026-11-30）。**スロット 0 はメインの系統（`init` とシェル）なので、
/// ほかのスロットの数である。** 本数は [`crate::arch::x86_64::USER_TASK_SLOTS`] の 1 つで決まる。
pub const DETACHED_TASKS: usize = crate::arch::x86_64::USER_TASK_SLOTS - 1;

/// 切り離しの 2 本目のタスクの添字（池の次。2026-11-30）。
const DETACHED_TASK_TAIL: usize = THREAD_TASK_FIRST + THREAD_TASKS;

/// 切り離しの `index` 本目のタスクの添字（2026-11-30）。**0 本目は [`RING3_TASK`]（4。位置を固定してある）で、
/// 1 本目から後は池の後ろに並ぶ。** スロットは `index + 1` である。
const fn detached_task(index: usize) -> usize {
    if index == 0 {
        RING3_TASK
    } else {
        DETACHED_TASK_TAIL + index - 1
    }
}

/// その添字が切り離しのタスクなら、その番号（[`detached_task`] の逆）。
///
/// **番号を 1 つずつ引いて比べる**——範囲の比べで書くと、切り離しが 1 本のとき（末尾に何も無い）に「いつも偽」の式になる。
const fn detached_index_of(task: usize) -> Option<usize> {
    let mut index = 0;
    while index < DETACHED_TASKS {
        if detached_task(index) == task {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// そのスロットが、切り離して走らせるタスクのものか（2026-11-30。以前の `detached_slot()` との比べを置き換えた）。
///
/// **このスロットに居るのは常に子である**（シェルはスロット 0 の深さ 1）。**Ctrl+C の終了処理が深さ 1 でも効くのは
/// ここだけである**（`interrupts::should_fold_excursion`）。
pub const fn is_detached_slot(slot: usize) -> bool {
    slot != 0 && slot < crate::arch::x86_64::USER_TASK_SLOTS
}

/// ハンドルが指すスロット（下の 8 ビット。[`ring3_task_handle`]）。**切り離しのスロットでなければ `None`。**
pub const fn slot_of_handle(handle: u64) -> Option<usize> {
    let slot = (handle & 0xff) as usize;
    if is_detached_slot(slot) {
        Some(slot)
    } else {
        None
    }
}

/// メインタスクの添字。bootstrap processor の既定タスクでもある（S4-c-3-1）。
const MAIN_TASK: usize = 0;

/// タスクごとの、ユーザーの実行の文脈が持つレジスタの組（FP の状態と FS・GS の基底。`ADR-0058` の Decision 1、
/// `ADR-0076`）。**名前は 2026-10-07 に `FP_AREAS` から直した**——FS・GS の基底を同じ組へ入れた後も、名前が FP だけを
/// 指していた。
///
/// # なぜ `scheduler` の中に置かないのか
///
/// **あのモジュールは「`&mut Scheduler` や `&Scheduler` を返す関数を足さない」
/// を明文の規則にしている**（`task/scheduler.rs` の doc）。**512 バイトの領域は
/// 参照で渡すしかない**ので、規則に触れずに置ける場所がここになる。
/// **触るのは [`schedule_switch`] だけで、そこは IF=0 かつ BKL の内側である。**
static mut USER_REGISTER_AREAS: [crate::arch::x86_64::UserRegisters; TASK_COUNT] =
    [crate::arch::x86_64::UserRegisters::fresh(); TASK_COUNT];

/// AP 用アイドルタスクの添字（S4-c-2）。AP の既定タスクである（S4-c-3-1）。
///
/// `pick_next` はワーカー（`1..=WORKER_COUNT`）しか巡回の候補にしないので、これが
/// 巡回で選ばれることはない。[`MAIN_TASK`] と同じ扱いで、落ち先としてだけ選ばれる
/// （[`default_task_for`]）。
const AP_IDLE_TASK: usize = WORKER_COUNT + 1;

/// BSP 用アイドルタスクの添字（W2-a。`ADR-0061` の決定 2）。**足した 1 本の次に置く**（W2-a では末尾だった。
/// M3a でスレッドのタスクの池を後ろへ足したので、添字を式で固定した）。
///
/// # なぜ要るのか
///
/// **待つタスクが出ると、実行可能な者が 1 本も居ない時点が生まれる。** **そのとき `hlt` する先が要る。**
/// **落ち先のタスクがその場で `hlt` する形は採らない**——**落ち先を選ぶのは `schedule_switch` の中、
/// すなわち割り込みハンドラの中であり、そこで眠るとBKLと割り込みの状態を持ったまま止まる。**
///
/// # W2-a では誰も選ばない
///
/// **`pick_next` の巡回はワーカーと [`RING3_TASK`] しか見ず、落ち先は [`default_task_for`] が
/// 返すメインである。** **したがって登録しても選ばれない**——**S4-c-2 で AP 用アイドルを
/// 「登録するが誰も走らせない」段階として入れたのと同じ形である。**
/// **選ぶようにするのは W2-c で、待つ者が出てからである。**
const BSP_IDLE_TASK: usize = WORKER_COUNT + 3;

/// スレッドのタスクの池の大きさ（M3a。`ADR-0085` の決定 2）。**システム全体で 4 本で、プロセスごとではない。**
///
/// **増やすのはこの定数 1 つである**（ガードページの名前 `THREAD_GUARD_NAMES` は同じ長さなので、型が合わなくなって
/// 足し忘れを止める）。1 本につき `.bss` が 68 KiB（スタック 64 KiB とガードページ）増え、`[TaskState; TASK_COUNT]`
/// のコピーも伸びる（`the_state_array_stays_small_enough_for_the_switch_frame` の上限を見直すこと）。**池が尽きたら
/// `clone` は `-EAGAIN` を返す**（入口を入れる段で）。
pub const THREAD_TASKS: usize = 4;

/// 池の最初のタスクの添字（BSP 用アイドルの次。末尾まで池である）。
const THREAD_TASK_FIRST: usize = BSP_IDLE_TASK + 1;

/// その添字が池のタスクか。
const fn is_thread_task(task: usize) -> bool {
    task >= THREAD_TASK_FIRST && task < DETACHED_TASK_TAIL
}

/// 起動で張るガードページの数（BSP の側。2026-10-13）——カーネルスタック 1、ワーカー、切り離しのタスク（2026-11-30 から
/// [`DETACHED_TASKS`] 本。以前は足した 1 本）、BSP 用アイドル、遠征スタック（スロット × 深さ）、スレッドのタスクの池。
/// **張る所を足したら、ここも足すこと**（`GUARD_PAGE_SLOTS` の doc が同じ内訳を言葉で持つ）。
const GUARD_PAGES_ON_THE_BSP: usize = 1
    + WORKER_COUNT
    + DETACHED_TASKS
    + 1
    + crate::arch::x86_64::USER_TASK_SLOTS * crate::arch::x86_64::MAX_EXCURSION_DEPTH
    + THREAD_TASKS;

// **ガードページの表が、扱う CPU の数の上限まで足りること**（2026-10-13。運用者の指摘）。BSP の側と、AP の 1 つにつき
// `GUARD_PAGES_PER_AP` 枚。`MAX_CPUS` が 2 なら 13 + 6 = 19 枚で、表は 64 枚ある（9 コアまで足りる）。足りなくなったら
// ここで止まる——表を増やすかは、そのときに決める。
const _: () = assert!(
    GUARD_PAGES_ON_THE_BSP
        + (common::percpu::MAX_CPUS - 1) * crate::arch::x86_64::GUARD_PAGES_PER_AP
        <= crate::arch::x86_64::GUARD_PAGE_SLOTS,
    "the table of guard pages (stack::GUARD_PAGE_SLOTS) is too small for MAX_CPUS"
);

/// Ring 3 を走らせるタスクの輪の長さ（M3a。2026-10-13）——切り離しのタスク、池、メインの順。
///
/// **`pick_next` は、今のタスクの次から輪を一巡して、走れる者を選ぶ。** **輪にしてあるのは、走れる者がどれも
/// 1 周のうちに必ず選ばれるようにするためである**——足した 1 本と池だけで回り続けてメインが選ばれない形を無くす
/// （以前は、足した 1 本 → 池 → 足した 1 本 → … と回りえた。運用者の指摘）。
///
/// **切り離しのタスクは、2026-11-30 から [`DETACHED_TASKS`] 本で、輪の頭に番号の順に並ぶ。** 1 本なら以前と同じ輪である。
const USER_RING_LEN: usize = DETACHED_TASKS + THREAD_TASKS + 1;

/// 輪の `position` 番目のタスク（`0..DETACHED_TASKS` が切り離しのタスク、その後の [`THREAD_TASKS`] 個が池、最後がメイン）。
const fn user_ring_member(position: usize) -> usize {
    if position < DETACHED_TASKS {
        detached_task(position)
    } else if position < DETACHED_TASKS + THREAD_TASKS {
        THREAD_TASK_FIRST + position - DETACHED_TASKS
    } else {
        MAIN_TASK
    }
}

/// タスクの、輪の中の位置。**輪に入っていなければ `None`**（ワーカーと 2 つのアイドル）。
const fn user_ring_position(task: usize) -> Option<usize> {
    if let Some(index) = detached_index_of(task) {
        Some(index)
    } else if is_thread_task(task) {
        Some(DETACHED_TASKS + task - THREAD_TASK_FIRST)
    } else if task == MAIN_TASK {
        Some(DETACHED_TASKS + THREAD_TASKS)
    } else {
        None
    }
}

/// そのコアの既定タスク（アイドル）を返す（S4-c-3-1）。
///
/// # なぜ「候補ゼロなら 0」ではいけないのか
///
/// `0` は bootstrap processor の担当なので、AP がここへ落ちると他コアのタスクを
/// 走らせる。一般則（落ち先は候補のフィルタを通らないので、どの層も参照されず検出器も
/// 鳴らない）は `docs/verification-coverage.md` の「フォールバックは層を素通りする」。
///
/// # 検査ではなく、選べない形にした
///
/// 落ち先をコアごとに持たせて、「落ち先が自コアの担当であること」を定義から成り立たせる。
/// 他コアのタスクへ落ちる経路が存在しない。対応は下の表明
/// （`the_fallback_of_every_core_is_a_task_that_core_owns`）が固定する。
///
/// メインが bootstrap processor のアイドルである。専用のアイドルタスクをもう 1 本
/// 足さないのは、タスク 0 が既にその役（実行可能な担当が無いときの落ち先）を果たして
/// いるためである。
///
/// # これは `MAX_CPUS = 2` でしか成り立たない
///
/// 失効条件と、上げるときに要る作業は ADR-0026 の「条件つきの安全」。
/// 対応は上と同じ表明が固定する。
const fn default_task_for(cpu: usize) -> usize {
    if cpu == common::percpu::BOOTSTRAP_PROCESSOR_SLOT {
        MAIN_TASK
    } else {
        AP_IDLE_TASK
    }
}

/// そのコアのアイドルタスク（W2-c-1。`ADR-0061`）。
///
/// **[`default_task_for`] と違う。** **あちらは「実行可能な担当が無いときの帰り先」で、
/// BSP ではメインである**（メインが帰り先の役を果たしている）。**こちらは「誰も走れないときに
/// `hlt` する先」である。**
///
/// **AP では同じものを指す**——**AP の帰り先は最初からアイドルである。**
const fn idle_task_for(cpu: usize) -> usize {
    if cpu == common::percpu::BOOTSTRAP_PROCESSOR_SLOT {
        BSP_IDLE_TASK
    } else {
        AP_IDLE_TASK
    }
}

/// 各ワーカーのカーネルスタックの大きさ。デモは浅いので 16KiB で足りる。
const TASK_STACK_SIZE: usize = 16 * 1024;

/// スタックの直下に置くガードページの大きさ（1 ページ）。
const GUARD_SIZE: usize = 4096;

/// 各ワーカーが GPR 照合を実行するラウンド数。
const ROUNDS_PER_WORKER: u64 = 3;

/// M5-d のワーカーが「ウィンドウ」を広げる遅延ループの回数。プリエンプトが set と store の
/// 間に落ちる確率を上げ、統計的レジスタ検証のウィンドウカウントを N > 0 に保つためである
/// （条件1）。widen feature で長くして、ウィンドウカウントが増えることで判定が正しく働くことを
/// 確かめる。
///
/// NOP そりではなくメモリカウンタの遅延ループにしている。NOP そりだと巨大なそりが
/// .text を膨らませ、カーネルイメージが 2MiB 境界をまたいで RIP/RSP が 2MiB ページに
/// 載り、H-2 やガードページ（4KiB 前提）を壊す（実際に踏んだ）。遅延ループは数命令で、
/// そりの長さがコード量に効かない。カウンタはメモリなので pattern レジスタも壊さない。
#[cfg(feature = "task-widen-preempt-window")]
pub(crate) const PREEMPT_WINDOW_SLED: usize = 4_000_000;
#[cfg(not(feature = "task-widen-preempt-window"))]
pub(crate) const PREEMPT_WINDOW_SLED: usize = 200_000;

/// ウィンドウを広げる遅延ループのカウンタ（メモリ上。レジスタを使わずに回すため）。
pub(crate) static mut PREEMPT_DELAY: u64 = 0;

/// 15 本の GPR の、`IrqContext` 先頭からのオフセット順に対応するタグ。
///
/// ワーカー本体は各レジスタへ `base + tag` を入れ、往復後に一致を照合する。
/// `rsp`（タグ 7 相当）は値レジスタではないのでこの検査には含めない。順序は
/// rax, rbx, rcx, rdx, rsi, rdi, rbp, r8..r15。
const GPR_TAGS: [u64; 15] = [0, 1, 2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15];

/// ワーカー本体が往復後に 15 本の GPR を書き出す共有バッファ。
///
/// 一度に 1 タスクしか走らないので共有でよい。M5-c は yield の往復から照合まで、
/// M5-d は set から store までが straight-line で、別タスクが割り込んでも
/// スイッチが保存・復元するのが検査の対象である。
pub(crate) static mut GPR_BUF: [u64; 15] = [0; 15];

/// M5-d のワーカーが「15 GPR を保持しているウィンドウ」に入っているかのフラグ。
///
/// ワーカー本体が rip 相対で、15 本を load した後 1、store した後 0 にする。
/// [`on_timer_tick`] は、これが 1 のときにプリエンプトした回数を数える
/// （条件1）。この回数が 0 なら統計的レジスタ検証は何も検証していない。
pub(crate) static mut IN_GPR_WINDOW: u8 = 0;

/// set と store のウィンドウでプリエンプトが起きた回数（条件1）。デモ後に報告し、
/// 0 でないことを確かめる。
static PREEMPT_IN_WINDOW: AtomicU64 = AtomicU64::new(0);

/// preempt-in-critical の破壊テストでの確認で、ワーカーが競合する共有ロック。
///
/// 破壊テストのビルドでは InterruptGuard が cli を落とす（IF=1 のまま）ので、ワーカー A が
/// これを保持したままスピンする間に timer がプリエンプトし、ワーカー B が同じ
/// ロックを取ろうとして二重取得検出が発火する。正常ビルドでは cli により保持中は
/// IF=0 で timer が来ないため、この競合は起きない。
#[cfg(feature = "task-preempt-in-critical")]
static DEMO_LOCK: common::critical::Locked<u64> = common::critical::Locked::new(0);

/// タスクの状態（S3-a）。
///
/// # なぜ `Running` を持たないのか
///
/// 「どのCPUがどのタスクを走らせているか」は [`CURRENT`] が既に持っている。
/// `Running(cpu)` はその逆マッピングなので、置くと同じ事実が 2 箇所に出て片方が必ず古くなる。
/// 走っているかは [`CURRENT`] から導く。
///
/// 実行中のタスクは [`Self::Ready`] のままである。`pick_next` が現タスクを返しうる契約
/// （ホストテストで固定）がそれを要求する。`Ready` は「実行可能」であって
/// 「走っていない」ではない。
///
/// # なぜ `cpu_id` をペイロードに持たないのか
///
/// `MAX_CPUS = 1` の現在はどの状態でも `cpu_id` が常に `0` で、値が分かれない間は
/// 分類の誤りが観測できない（`verification-coverage.md` の一般則）。値が分かれるのは
/// `cpu_id()` が実 ID を返す S3-b なので、そこで必要性を判断する。先回りして置かない。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TaskState {
    /// スロットがまだ作られていない（`static` の初期値）。
    ///
    /// `Finished` と区別する。「まだ作られていない」を「終了済み」と書くのは嘘で、
    /// 会計でこの 2 つを足し合わせると意味を持たない。
    ///
    /// この値は `pick_next` から観測されない。全 3 スロットは
    /// `run_cooperative_demo`（`main.rs` で `irq::unmask(0)` より前に呼ばれる）が
    /// `init_task` で埋めるので、最初のティックが来る時点では残っていない。観測され
    /// ないことに依存はしていない（`pick_next` は `Ready` 以外を選ばない）。
    Uninitialized,
    /// 実行可能。実行中のタスクもこの状態である（上記）。
    Ready,
    /// 実行不可だが終了はしていない。メイン（ワーカーが尽きたときだけ戻る）と、
    /// 締切でデモを止められたワーカーがこれである。
    ///
    /// メイン（タスク 0）が候補にならないのは `pick_next` のループ範囲によるもので、
    /// 状態が `Blocked` であることは除外の理由ではない。`pick_next` は
    /// `1..=WORKER_COUNT` しか候補にせず、タスク 0 は「他に誰もいないとき」の
    /// 帰り先としてしか返らない（ホストテスト
    /// `main_is_never_picked_as_a_rotation_candidate` が固定している）。
    /// メインを `Ready` にしても走るようにはならない。動く理由を取り違えないよう
    /// 書いておく。
    /// **`Waiting` と分けてある（W2-b。`ADR-0061` の決定 3）。**
    /// **こちらは「実行不可の理由が欄の外に在る」**——**メインは帰り先だから、ワーカーは
    /// 締切で止めたから走らない。** **起こす側が「どの合図で起こすか」を欄から引けない。**
    Blocked,
    /// 合図を待っている（W2-b。`ADR-0061` の決定 3）。**理由は欄が持つ。**
    ///
    /// # なぜ [`Blocked`] と分けるのか
    ///
    /// **起こす側が合図で引くためである。** **混ぜると、締切で止めたワーカーをキー入力で
    /// 起こす形が作れてしまう**（[`Blocked`] の doc）。
    ///
    /// # W2-b では誰もこの状態にならない
    ///
    /// **欄と遷移の置き場だけを足した段階である。** **待たせるのは W2-c で、`read(0)` が
    /// 前景の持ち主を待たせるときである。** **起こすのは IRQ1 のハンドラである。**
    ///
    /// # W2-b では 1 理由だったが、Y-b で集合になった
    ///
    /// **`ADR-0066` の Q3 である**——**Seinas は入力とソケットの両方を待つ。** **起こす側は
    /// [`WaitSet`] に「その理由が入っているか」で引く。**
    ///
    /// [`Blocked`]: TaskState::Blocked
    Waiting(WaitSet),
    /// 全ラウンドを終えた。以後スケジューラはこのタスクを選ばない。
    Finished,
}

/// 何を待っているか（W2-b。`ADR-0061` の決定 4）。
///
/// **最初はキーボードだけだった。** **W2-d+ でタイマを足した**（`ADR-0062`）。**I/O の完了は
/// 足さない**——**virtio は既に BKL を解いて眠る形を持っている**（`ADR-0036`）。
///
/// **`Copy` である必要がある**——`TaskState` が `Copy` で、`scheduler::state()` が値で返す
/// （以前は `scheduler::states()` が配列で返していた。2026-10-13 に消した）。
// **作るのは W2-c-2 の `read(0)` である。**
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wait {
    /// 端末からのバイトを待っている（前景の持ち主だけがこの状態になる。`ADR-0061` の決定 1）。
    Keyboard,
    /// 切り離して起動した子が終わるのを待っている（`ADR-0063` の (b2)）。
    ///
    /// **ハンドルは世代つきである**——**`(世代 << 8) | スロット`。** **終わった子のハンドルで次の子を
    /// 待つ形を、構造で防ぐ**（[`ring3_task_handle`] の doc）。
    Child {
        /// 待っている子のハンドル。
        handle: u64,
    },
    /// パイプにバイトが溜まるのを待っている（`ADR-0063` の (b3)）。**書き手が起こす。**
    PipeReadable {
        /// `crate::pipe` の表の添字。
        pipe: u8,
    },
    /// パイプに空きができるのを待っている（`ADR-0063` の (b3)）。**読み手が起こす。**
    PipeWritable {
        /// `crate::pipe` の表の添字。
        pipe: u8,
    },
    /// 単調なティックが締切に届くのを待っている（W2-d+。`ADR-0062`）。
    ///
    /// **締切は `nanosleep` の締切であって、安全網ではない**——**本番の待ちに上限は
    /// 置かない**（`ADR-0061`）。**起こすのはタイマ割り込みである**
    /// （`wake_expired_timers`）。
    Timer {
        /// 起こしてよい最初の単調なティック（`idt::monotonic_ticks` の値）。
        deadline: u64,
    },
    /// 待ち行列に接続が来るのを待っている（`ADR-0064`）。**`connect` が起こす。**
    SocketAcceptable {
        /// `crate::socket` の listener の添字。
        listener: u8,
    },
    /// ソケットにバイトが来るのを待っている（`ADR-0064`）。**相手側の書きと閉じが起こす。**
    SocketReadable {
        /// `crate::socket` の接続の添字。
        conn: u8,
        /// 待っている側。
        side: crate::socket::Side,
    },
    /// ソケットに空きができるのを待っている（`ADR-0064`）。**相手側の読みと閉じが起こす。**
    SocketWritable {
        /// `crate::socket` の接続の添字。
        conn: u8,
        /// 待っている側。
        side: crate::socket::Side,
    },
    /// futex のアドレスで待っている（`ADR-0081` の Addendum。2026-10-14。`ADR-0085` の決定 4）。**キーはプロセス（スロット）と
    /// ユーザーのアドレスの組である**——同じアドレスでも別のスロットのプロセスは起こさない。**起こすのは `FUTEX_WAKE` と、
    /// スレッドの終わり（`CLONE_CHILD_CLEARTID` のアドレス）である。**
    Futex {
        /// Ring 3 のスロット（プロセス）。**`u8` にしてあるのは、`Wait` の大きさ（16 バイト。`Timer` の締切と同じ）を
        /// 増やさないため**——`WaitSet` は `TaskState` に入り、切り替えと待ちの枠に乗る。
        slot: u8,
        /// ユーザーのアドレス（4 バイト境界）。
        address: u64,
    },
    /// `flock` の取り直し待ち（`ADR-0087`。2026-10-16）。キーは ext2 の inode 番号。放した側が起こす（空振りを許す）。
    FileLock { inode: u32 },
    /// eventfd の値が 0 で、`read` が待つ（2026-10-19）。書いた側が起こす（`crate::eventfd::write`）。
    EventFdReadable { id: u8 },
    /// eventfd の値が最大で、`write` が待つ（2026-10-19）。読んだ側が起こす（`crate::eventfd::read`）。
    EventFdWritable { id: u8 },
    /// timerfd の満了がまだで、`read` が待つ（2026-10-19）。**締切は同じ集合の `Timer` の理由が受け持つ**（ティックの
    /// `wake_expired_timers` が起こす）。こちらは `timerfd_settime` と、最後のコピーを閉じたときに起こす。
    TimerFdReadable { id: u8 },
    /// `epoll_pwait` で待つ（2026-10-19。`ADR-0088`）。**どの epoll かは持たない**——ソケット・パイプ・eventfd・timerfd の
    /// 変化と、epoll の項目の足し・付け直しで、epoll で待つ者を全部起こす（`crate::epoll::notify`。空振りを許す。起きた
    /// 側が問い合わせ直す）。timerfd の締切は同じ集合の `Timer` の理由が、入力は `Keyboard` の理由が受け持つ。
    Epoll,
}

/// 待ちの種類（2026-10-20）。**プロセスの終わりの印が起こした待ちと、印を見て出た待ちを、種類ごとに数えるために持つ**
/// （起動時の確かめが、確かめのイメージの前後の差を `process-end:` の行に出す）。集合の種類は、先頭の理由の種類である（[`WaitSet::kind`]）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WaitKind {
    Pipe,
    Socket,
    EventFd,
    TimerFd,
    Epoll,
    Keyboard,
    Timer,
    Futex,
    FileLock,
    Child,
}

/// [`WaitKind`] の数。
pub const WAIT_KINDS: usize = 10;

impl WaitKind {
    /// 行に出す順と名前。
    pub const ALL: [(WaitKind, &'static str); WAIT_KINDS] = [
        (WaitKind::Pipe, "pipe"),
        (WaitKind::Socket, "socket"),
        (WaitKind::EventFd, "eventfd"),
        (WaitKind::TimerFd, "timerfd"),
        (WaitKind::Epoll, "epoll"),
        (WaitKind::Keyboard, "keyboard"),
        (WaitKind::Timer, "timer"),
        (WaitKind::Futex, "futex"),
        (WaitKind::FileLock, "file lock"),
        (WaitKind::Child, "child"),
    ];
}

impl Wait {
    /// 待ちの種類。
    pub fn kind(self) -> WaitKind {
        match self {
            Wait::Keyboard => WaitKind::Keyboard,
            Wait::Child { .. } => WaitKind::Child,
            Wait::PipeReadable { .. } | Wait::PipeWritable { .. } => WaitKind::Pipe,
            Wait::Timer { .. } => WaitKind::Timer,
            Wait::SocketAcceptable { .. }
            | Wait::SocketReadable { .. }
            | Wait::SocketWritable { .. } => WaitKind::Socket,
            Wait::Futex { .. } => WaitKind::Futex,
            Wait::FileLock { .. } => WaitKind::FileLock,
            Wait::EventFdReadable { .. } | Wait::EventFdWritable { .. } => WaitKind::EventFd,
            Wait::TimerFdReadable { .. } => WaitKind::TimerFd,
            Wait::Epoll => WaitKind::Epoll,
        }
    }
}

/// 1 つのタスクが同時に待てる理由の本数（`ADR-0066` の Y-b）。
///
/// # 設計の見込みは 8 だった。測って 4 にした
///
/// **`ADR-0066` の Q3 は「小さな固定長」を 8 と見込んでいた。** **2 つの実測で 4 に決めた。**
///
/// **1 つ目——v1 で塞がりうる理由の本数。** **入力 1**（キーボードは 1 つで、添字を持たない）
/// **＋ listener 1**（[`crate::socket::MAX_LISTENERS`]）**＋ 接続 2**
/// （[`crate::socket::MAX_CONNECTIONS`]）**＝ 4 である。** **これが `poll` に渡せる fd の
/// 上限でもある**（`crate::syscall` の `MAX_POLL_FDS`）。
///
/// **2 つ目——コピーの費用。** **`TaskState` は `Copy` で、`scheduler::states` が配列で
/// 返す**ので、**この型の大きさが `schedule_switch` のフレームに乗る。** **実測**（`size_of` の
/// コピーで測った。2026-09-21）——**`[TaskState; TASK_COUNT]` は 96 バイト（いまの 1 理由）/
/// 432 バイト（4 本）/ 816 バイト（8 本）。** **遠征スタックの高水位は残り 904 バイトである**
/// （`ADR-0066` の Q4）——**8 本は入らない。**
///
/// **見直すきっかけ**——**[`crate::socket::MAX_CONNECTIONS`] を広げるとき。** **同じ段階で一緒に上げること**
/// （**上げると `[TaskState; TASK_COUNT]` のコピーも伸びるので、遠征スタックを測り直す**）。
pub const MAX_WAIT_REASONS: usize = 4;

/// 待っている理由の集合（`ADR-0066` の Q3）。**起こす条件は「`on ∈ S`」である。**
///
/// # なぜ集合にするのか
///
/// **Seinas は入力とソケットの両方を待つ**（`docs/wayland-inventory.md` の実測）。
/// **理由が 1 つしか入らない欄では、どちらか一方しか待てない。**
///
/// # 起こす側は理由を運ばない
///
/// **`wake_tasks_waiting_on` は今までどおり合図 1 つで引く**——**変わったのは突き合わせ方
/// （完全一致 → 所属）だけである。** **起こされた側が、集合の各理由を非ブロッキングで
/// 問い合わせ直す**（`crate::syscall` の `poll`）。**空振りで起こしてよい形は W2-c からの
/// ものである**（`ADR-0061`）。
///
/// # 固定長で、並べ替えない
///
/// **ヒープは無い。** **余ったスロットには前の値が残るので、生きているのは先頭 `len` 本だけである**
/// ——**比較と表示は前列だけを見る**（下の `PartialEq` と `Debug`）。
#[derive(Clone, Copy)]
pub struct WaitSet {
    /// 理由の並び。**生きているのは先頭 [`Self::len`] 本である。**
    reasons: [Wait; MAX_WAIT_REASONS],
    /// 入っている本数。
    len: u8,
}

impl WaitSet {
    /// 理由 1 本の集合（**W2-b からの `Waiting(Wait)` と同じもの**）。
    pub const fn single(on: Wait) -> Self {
        Self {
            reasons: [on; MAX_WAIT_REASONS],
            len: 1,
        }
    }

    /// 空の集合。**[`Self::push`] で足す。**
    pub const fn empty() -> Self {
        Self {
            reasons: [Wait::Keyboard; MAX_WAIT_REASONS],
            len: 0,
        }
    }

    /// 理由を足す。**既に入っていれば足さない**（集合である）。**満杯なら `false` を返す。**
    pub fn push(&mut self, on: Wait) -> bool {
        if self.contains(on) {
            return true;
        }
        if self.len as usize == MAX_WAIT_REASONS {
            return false;
        }
        self.reasons[self.len as usize] = on;
        self.len += 1;
        true
    }

    /// その理由が入っているか。**これが起こす条件そのものである**（`wake_tasks_waiting_on`）。
    pub fn contains(&self, on: Wait) -> bool {
        self.reasons[..self.len as usize].contains(&on)
    }

    /// 入っている本数。
    pub fn len(&self) -> usize {
        self.len as usize
    }

    /// 集合の種類——先頭の理由の種類（2026-10-20。`poll` の集合は、渡された最初の fd の種類になる）。空なら `None`。
    pub fn kind(&self) -> Option<WaitKind> {
        self.reasons[..self.len as usize]
            .first()
            .map(|reason| reason.kind())
    }

    /// futex 以外の理由が 1 本でも入っているか（futex の行き詰まりの判定。`another_task_of_the_slot_could_wake`）。
    /// **futex 以外の理由は、プロセスの外（パイプの相手・ソケットの相手・キーボード・タイマ）が起こせる。**
    pub fn has_a_reason_other_than_futex(&self) -> bool {
        self.reasons[..self.len as usize]
            .iter()
            .any(|reason| !matches!(reason, Wait::Futex { .. }))
    }

    /// そのスロット（プロセス）の futex の理由が入っているか（アドレスは問わない。M3a の 3-1b。プロセスの終わりの印が起こした
    /// futex の待ちを数える `wake_waiting_tasks_of_slot`）。
    pub fn waits_on_a_futex_of_slot(&self, slot: u8) -> bool {
        self.reasons[..self.len as usize]
            .iter()
            .any(|reason| matches!(reason, Wait::Futex { slot: s, .. } if *s == slot))
    }

    /// 1 本も入っていないか。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// タイマの理由が入っていれば、その締切（`wake_expired_timers` が使う）。
    ///
    /// **先に見つかった 1 本を返す。** **v1 では `nanosleep` の 1 本だけで、集合に 2 本の
    /// タイマは入らない**（`poll` はタイマを集合へ入れない。`crate::syscall` の `poll`）。
    pub fn timer_deadline(&self) -> Option<u64> {
        self.reasons[..self.len as usize]
            .iter()
            .find_map(|reason| match reason {
                Wait::Timer { deadline } => Some(*deadline),
                _ => None,
            })
    }
}

impl PartialEq for WaitSet {
    /// **生きている前列だけを比べる**（余ったスロットには前の値が残るので、全部を比べると嘘になる）。
    ///
    /// **並びも見る**——**同じ理由を違う順で入れた 2 つは等しくない。** **組む場所は 1 つで、
    /// 順は渡された fd の順である**ので、v1 では区別が要る場面が無い。
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len
            && self.reasons[..self.len as usize] == other.reasons[..other.len as usize]
    }
}

impl Eq for WaitSet {}

impl core::fmt::Debug for WaitSet {
    /// **生きている前列だけを出す**（余ったスロットを出すと、ログに死んだ理由が並ぶ）。
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_list()
            .entries(self.reasons[..self.len as usize].iter())
            .finish()
    }
}

impl TaskState {
    /// `pick_next` が選んでよい状態か。
    ///
    /// `runnable: bool` からの置き換えで、この 1 関数が旧フィールドの役割を担う。
    /// 判定を 1 箇所に集めてあるので、状態を増やしたときに選択可否を決め忘れない。
    ///
    /// **W2-b で [`TaskState::Waiting`] を足したが、ここは変えていない**——**`Ready` だけが
    /// 実行可能である。** **待っているタスクは選ばれない**（それが待つということである）。
    const fn is_runnable(self) -> bool {
        matches!(self, Self::Ready)
    }
}

/// タスク 1 本ぶんの状態。
#[derive(Clone, Copy)]
struct Task {
    /// 保存された RSP（この値が指す先が `IrqContext`）。実行中は無効。
    saved_stack_pointer: u64,
    /// このタスクのカーネルスタック頂点（RSP0 用。§2.2、およびスタック範囲の
    /// 上端）。
    // no-swap の破壊テストのビルドではスイッチしないので RSP0 更新へ進まず未読になる。
    #[cfg_attr(feature = "task-switch-no-swap", allow(dead_code))]
    stack_top: u64,
    /// このタスクのカーネルスタック下端（スタック混在検査に使う）。
    #[cfg_attr(feature = "task-switch-no-swap", allow(dead_code))]
    stack_bottom: u64,
    /// このタスクの状態（S3-a）。
    ///
    /// 以前は `runnable: bool` だった。`false` が「メイン（ワーカー終了時のみ戻る）」と
    /// 「終了済み」の 2 つの意味をまとめていたので、状態機械へ広げて分けた。
    /// 選択可否は [`TaskState::is_runnable`] が決める。
    state: TaskState,
    /// GPR 照合の基準値（タスク固有）。ワーカーのみ使う。
    base: u64,
    /// 残りラウンド数（M5-c の協調デモ用）。0 になったら終了する。
    rounds_left: u64,
    /// このタスクが照合を実行した回数（進捗の会計用）。
    iterations: u64,
    /// このタスクが再開された回数（会計用）。
    resumes: u64,
    /// このタスクの RSP0（W1-a で置き場を作り、W1-b で使い始めた）。
    ///
    /// # なぜタスクが「値」を持つのか。**置き場を分けられないから**
    ///
    /// **RSP0 は TSS の決まった欄である**（`gdt::set_active_kernel_entry_stack_top` が
    /// `PerCpu::this_cpu_ptr(TSS)` の `privilege_stack_table[0]` を書く。実測）。
    /// **スロットで引く形にできない。** **タスクが値を持ち、切り替えで
    /// 入れ替えることになる。**
    ///
    /// **値は「そのタスクが Ring 3 の遠征に入っていなければカーネルスタック頂点、
    /// 入っていればその深さの遠征スタックの上端」である**——**いまは大域の深さから
    /// 計算している**（`kernel/src/userland.rs` の `main_rsp0_top`。実測）。
    ///
    /// **W1-b で `schedule_switch` が `stack_top` の代わりにこれを書く。**
    /// **切り替えの側に「遠征中か」の分岐は足さない。**
    ///
    /// **W1-b で使い始めた**（`schedule_switch` がこれを書く）。
    kernel_entry_stack_top: u64,
    /// このタスクが Ring 3 の遠征に入っている深さ（W1-b）。**0 なら入っていない。**
    ///
    /// # なぜタスクが持つのか
    ///
    /// **スタック混在の検査が、どのスタックを期待してよいかを決めるためである。**
    /// **深さ 0 ならカーネルスタック、深さ `n` ならそのタスクの深さ `n` の
    /// 遠征スタックである。**
    ///
    /// **`ring3` 側の深さと二重に持っているのではない。** **あちらは「いま走って
    /// いる遠征の深さ」で、こちらは「このタスクへ戻るとき、どこに居ることに
    /// なっているか」である**——**`kernel_entry_stack_top` が TSS と対になっているのと同じ形である。**
    ///
    /// **値は「入っている遠征の数」である（W1-c-3b で揃えた）。** **0 は遠征に入って
    /// いない。** **W1-b は入口で増やす前の数を控えていた**——**最初の遠征の最中も 0 だった**
    /// （`ADR-0060` の W1-c-3 の Addendum の表）。
    excursion_depth: usize,
    /// このタスクが Ring 3 の遠征で載せている CR3 の値（W1-b-2）。**0 なら載せていない。**
    ///
    /// # なぜ「空間」ではなく「値」なのか
    ///
    /// **`Task` は `Copy` で、`AddressSpace` は持ち主が 1 つの型である**
    /// （`destroy(self)` が自分を消費する）。**タスクへ空間を移すことはできない。**
    /// **持ち主は `UserProcess` のまま動かさず、タスクは「載せる値」だけを持つ**
    /// ——**`kernel_entry_stack_top` と同じ形である**（`ADR-0060`）。
    ///
    /// # 不変条件——**0 以外を持つのは、その空間の持ち主が生きている間だけである**
    ///
    /// **型が寿命を守らなくなる。** **破れると、死んだページテーブルを載せる**
    /// ——**静かに効く側である。** **守りは 2 つある。**
    ///
    /// - **遠征の戻りが必ず元の値へ戻す**（`userland::run_loaded_program`）。
    ///   **載せてから戻すまでの間に抜ける経路は `halt_forever` の 2 つだけで、
    ///   そこでは以後何も走らない**（実測）。**`ring3::run_excursion` は終了と、例外による終了処理の
    ///   2 つの longjmp でしか戻らず、Ctrl+C も終了処理として戻る。**
    /// - **破棄の経路が、その空間を指したままのタスクを見つけたら消す**
    ///   （[`forget_page_table_root_if`]。**ユーザープロセスの空間を破棄する箇所は 1 つだけである**。実測）。
    ///   **入れ子の `spawn` は同じタスクの上で走るので、無条件には消さない**
    ///   ——**子の空間を破棄する時点で、タスクの値は既に親の空間へ戻っている。**
    ///
    /// **使うのは W1-c である**（`schedule_switch` がこれを載せる）。
    page_table_root: u64,
    /// このタスクの回復点のアドレス（W1-a で置き場を作り、W1-b で使い始めた）。
    ///
    /// # これも「値」である
    ///
    /// **`CURRENT_RECOVERY` はアセンブラが `[rip + sym]` で読む**（実測。
    /// `kernel/src/arch/x86_64/ring3.rs` の 2 つの `global_asm!`）。**単一の既知のアドレスで
    /// なければならないので、スロットで引く形にできない。**
    ///
    /// **W1-b で使い始めた**（`schedule_switch` が入れ替える）。
    current_recovery: u64,
    /// このタスクを走らせてよいコア（S4-c-1）。
    ///
    /// # なぜ静的な担当なのか
    ///
    /// タスクのコア間移動を実装しないと決めてある（ADR-0023 Addendum §5）。
    /// `GPR_BUF` の安全がそれに依存するためで、負荷分散を実装しないこととは理由が
    /// 別である。動的な affinity は負荷分散へ踏み込むので採らない。
    ///
    /// # これが第 1 層である
    ///
    /// 同じタスクが 2 コアから選ばれる危険に対する守りは 2 層あり、こちらが先に防ぐ。
    /// 第 2 層（候補が他コアの `CURRENT` に入っていないこと）は S4-c-3 で入れる予定で、
    /// 本番では発火条件が無い構造的なガードになる。
    ///
    /// この段階（S4-c-1）では全タスクが bootstrap processor の担当なので、候補集合は
    /// 今までと同じで振る舞いは変わらない。
    owner: usize,
    /// このタスクが使う Ring 3 のスロット（M3a。`ADR-0085` の決定 2）。
    ///
    /// **以前はタスクの添字から決めていた**（[`ring3_slot_of`]。足した 1 本だけが 1）。**スレッドのタスクは、作った
    /// スレッドのプロセスのスロットをコピーするので、添字からは決まらない**——欄で持つ形にした。**登録と起動で書き、切り替えの
    /// 検算（`schedule_switch`）とそのタスク自身（[`current_ring3_slot`]）が読む。** この段では、値は今までと同じである
    /// （足した 1 本が 1、ほかは 0）。
    ring3_slot: usize,
}

const EMPTY_TASK: Task = Task {
    saved_stack_pointer: 0,
    stack_top: 0,
    stack_bottom: 0,
    kernel_entry_stack_top: 0,
    excursion_depth: 0,
    page_table_root: 0,
    current_recovery: 0,
    state: TaskState::Uninitialized,
    base: 0,
    rounds_left: 0,
    iterations: 0,
    resumes: 0,
    // 既定は bootstrap processor。S4-c-2 の AP 用タスクだけがこれを上書きする。
    owner: common::percpu::BOOTSTRAP_PROCESSOR_SLOT,
    ring3_slot: 0,
};

// スケジューラのグローバル状態は [`scheduler`] モジュールが持つ。
//
// # 保護の契約（S0-bで別名違反を解消した）
//
// かつてここには `static mut SCHEDULER` があり、次の 3 つの文脈から構造体全体への
// `&mut` を作っていた。
//
// 1. 起動時の単一文脈: [`setup_tasks`] と [`setup_preemptive_tasks`]
//    （後者は `InterruptGuard` で IF=0 にしてから触る）
// 2. IF=0 の割り込みハンドラ: [`on_yield`] / [`on_timer_tick`] は割り込みゲート経由で
//    入るので IF=0。そこから [`schedule_switch`] が触る
// 3. IF=1 のワーカーコールバック: [`current_task_base`] / [`verify_preemptive_gprs`]
//    などがワーカー本体（`global_asm!`）から呼ばれる。偽 `IrqContext` の RFLAGS は
//    `0x202`（IF=1）なので、割り込み許可のまま走る
//
// 文脈 2 と 3 は同一コア上で本当に並行する。プリエンプティブデモはタイマ稼働後に
// 始まるので、IF=1 のワーカーがスケジューラを触っている最中にタイマが入る。触る
// フィールドが別でも、2 つの `&mut` が同時に生きること自体が Rust の別名規則違反で、
// `MAX_CPUS > 1` を待たずに現在も未定義動作だった。
//
// S0-b で実体を [`scheduler`] モジュールへ移し、外へはフィールド単位の操作だけを
// 出した。構造体全体への参照は、モジュールの外からは書こうとしても書けない。
// フィールドごとにどの文脈が触るか、どれが volatile を要するかは [`scheduler`] の
// モジュールコメントの表にある。
//
// 例外・NMI・パニックの各経路はスケジューラを触らない（`idt` から
// `crate::task` を呼ぶのは `on_yield` と `on_timer_tick` の 2 箇所だけで、
// どちらも IRQ 経路である。実測で確認した）。

/// 現在実行中のタスクのインデックス（コアごと。seam整備3d、ADR-0023）。
///
/// M5-c の当初は `Scheduler` の `current` フィールドだった。「現在のタスク」は
/// コアローカルな概念（各コアが別のタスクを走らせる）なので、per-CPU が正しい
/// 単位である。`tasks` 配列は BKL 下で共有しうる（全コアが同じタスク表を見る）
/// が、「そのうちどれを今走らせているか」はコアごとに異なる。
///
/// # `AtomicUsize` にする理由（`static mut usize` ではなく）
///
/// 読み手にはプリエンプティブデモのワーカー（[`preemptive_loop_top`] /
/// [`verify_preemptive_gprs`] 経由）が含まれ、そこは IF=1（プリエンプト可）で
/// 走る。その読みと、timer 割り込み（[`on_timer_tick`] → [`schedule_switch`] →
/// [`set_current_index`]）の書きは、同一コアでも Rust のメモリモデル上「並行」で
/// あり、非アトミックだとデータ競合＝未定義動作になる。x86 で整列 `usize` の読みが
/// 分割されないのは事実だが、それは Rust の規則を満たす根拠にはならない。よって
/// `AtomicUsize` にし、`Relaxed` で読み書きする（GDT/TSS の 3c と違い、`usize` は
/// アトミックにできる。3b の `CRITICAL_NESTING_DEPTH` と同じ形）。x86 では
/// `Relaxed` の load/store は素の `mov` にコンパイルされるので実行時コストは無い。
/// 非mut static になるので `static mut` も不要になる。
///
/// # 型検査が証明すること / 人間が確認すること（分けて書く）
///
/// - 型検査が証明した: `Scheduler` に `current` フィールドは存在せず、それを参照する
///   コードも存在しない。フィールドごと削除したので、旧 `sched.current` が 1 つでも
///   残ればコンパイルが通らない
/// - grep と構造レビューが確認した（コンパイラは証明していない）: 「現在のタスク」に
///   相当する別の状態が他に無いこと。別の `static` が「最後に走ったタスク」等を持って
///   いてもコンパイルは通るので、これは人間の確認である
///   （`docs/verification-coverage.md` の「二重の真実」）
///
/// # `MAX_CPUS > 1` で顕在化する前提
///
/// 初期値 `[0; MAX_CPUS]` は「全コアがタスク 0 を current として始まる」を意味する。
/// `MAX_CPUS = 1` では正しいが、`MAX_CPUS > 1` では各 AP の起動時に別途 current を
/// 設定するか sentinel を置く必要がある。この前提は `cpu_id() < MAX_CPUS` の境界
/// （`common::percpu`）と同じクラスタで、`docs/deferred-decisions.md` の
/// 「per-CPU seam が MAX_CPUS > 1 で顕在化する前提」に一覧化してある。
static CURRENT: PerCpu<AtomicUsize> =
    PerCpu::new([const { AtomicUsize::new(NO_CURRENT_TASK) }; MAX_CPUS]);

/// 破壊テストでの確認から現在タスクを読む（S3-b-2b-2、`smp-ap-touch-scheduler-test`）。
///
/// AP から呼ぶと sentinel を読んで停止するのが正しい。
#[cfg(feature = "smp-ap-touch-scheduler-test")]
pub fn debug_read_current_index() -> usize {
    current_index()
}

/// 今のタスクの番号。**まだ誰も走らせていなければ `None`（W1-b）。**
///
/// # [`current_index`] と違い、止めない
///
/// **あちらは「読んだ以上、答えが要る」場面のためにある**——**答えが無いのは
/// スケジューラへ AP が入ったことを意味するので、丸めずに落とす。**
///
/// **こちらは「書く先が在れば書く」場面のためにある。** **起動の途中、
/// タスクが 1 本も割り当てられていない時点で Ring 3 の遠征が走る**
/// （`ring3` の検算と `syscall` の probe。**実測で、ここを `current_index` に
/// すると起動が止まった**）。**そのとき控える先が無いのは正常である**
/// ——**戻る先のタスクが存在しないので、控えても誰も読まない。**
///
/// **黙って飛ばしているのではない。** **飛ばしたことは観測できる**
/// ——**`CURRENT` が番兵であることが、その時点の状態そのものである。**
fn current_index_if_any() -> Option<usize> {
    let value = CURRENT.this_cpu().load(Ordering::Relaxed);
    (value != NO_CURRENT_TASK).then_some(value)
}

/// Ring 3 を同時に走らせるために足したタスクの添字（W1-c-1 で足し、W1-c-3 で名前を付けた）。
///
/// **Ring 3 のスロット 1 を使う。**
///
/// **添字は `WORKER_COUNT + 2`（= 4）で固定してある（W2-a で書き換えた）。** **以前は
/// `TASK_COUNT - 1` だった**——**W2-a で `TASK_COUNT` が増えると 5 へ動き、判定の側が読む
/// 行の文言（`switches out of an excursion: task 4 = `）が指す先が変わる**（`xtask` の
/// `cmd_concurrent_task`）。**添字を式で導くのをやめ、位置を固定した。**
const RING3_TASK: usize = WORKER_COUNT + 2;

/// タスクの添字から決まる、登録時の既定の Ring 3 のスロット（W1-c-3）。
///
/// **切り離しの `index` 本目のタスク（[`detached_task`]）が `index + 1` を使い、ほかはすべて 0 である**（2026-11-30。
/// 以前は「スロット 1 を使うのは [`RING3_TASK`] だけ」だった。切り離しが 1 本なら同じである）。
/// **メインのタスク（`init` とシェルの系統）が 0 を使う。** **デモのワーカーと AP 用アイドルは
/// Ring 3 へ降りないので、0 を返しても誰も読まない。**
///
/// **M3a から、走っている間に読むのは `Task` の欄である**（`scheduler::ring3_slot`。[`Task::ring3_slot`] の doc）。
/// **これは起動（[`start_ring3_task`]）が欄へコピーする既定と、添字で決まる所（ハンドルと Ctrl+C の届け先の選び方）だけが使う。**
/// スレッドのタスクの既定は 0 だが、起こすときに作った側のスロットを欄へコピーする。
const fn ring3_slot_of(task: usize) -> usize {
    match detached_index_of(task) {
        Some(index) => index + 1,
        None => 0,
    }
}

/// Ctrl+C を届ける、カーネルで待っている子のスロット（2026-11-05。`ADR-0063` の Addendum）。**居なければ `None`。**
///
/// **キーボードを待っている子には届けない**（運用者の決定。2026-11-06）——`zi`・`less`・`cat` は、Ctrl+C の後も今までどおり走り続ける。
/// Linux の cooked な端末では、これらは `SIGINT` で終わる（`ADR-0063` の Addendum）。
///
/// **前景の系統（スロット 0）の子を先に見る**——シェルの `a | b` の右である。スロット 0 の深さ 1 はシェル自身なので、深さ 2 以上の
/// ときだけ子である。次に、切り離して起動したタスク（スロット 1 から。深さ 1 から子である）を、スロットの順に見る（2026-11-30 から。
/// 以前は切り離しが 1 本だった）。**1 回の押しで終わらせるのは 1 本で**
/// （`crate::interrupts` の畳む形と同じ）、見るのは主スレッドのタスクが待っていることだけである。Ring 3 を走っている子には、今までどおり
/// ティックが畳む形で届く。
///
/// `ctrl-c-detached-first-test` の構成は、切り離した 1 本を先に見る（zeyes-min だけを終わらせて、コンポジタが残ることを確かめる）。
///
/// **走れる子が 1 本でも居れば、届けない**（2026-12-01）。走れる子は、ティックが Ring 3 で割り込んだときに畳む形で止まる
/// （82 の前からの形）。以前はここで、待っている子へすぐ届けていた。`spin | cat` で、`cat` がパイプで待ち、`spin` が
/// 走れるがまだ CPU に載っていない間に、ティックが BSP 用アイドルを割り込むと、走り続ける `spin` ではなく `cat` が
/// 終わった（シェルは `spin` を待ち続ける）。全検査の打鍵を落とす形の `--shell-test` で、3 回に 1〜2 回落ちていた。
pub fn slot_of_waiting_child() -> Option<usize> {
    let view = |task: usize, minimum_depth: usize| ChildView {
        slot: ring3_slot_of(task),
        is_child: scheduler::excursion_depth(task) >= minimum_depth,
        state: scheduler::state(task),
    };
    let foreground = view(MAIN_TASK, 2);
    let detached: [ChildView; DETACHED_TASKS] =
        core::array::from_fn(|index| view(detached_task(index), 1));
    choose_waiting_child(
        foreground,
        &detached,
        cfg!(feature = "ctrl-c-detached-first-test"),
    )
}

/// Ctrl+C の届け先を選ぶために見る、1 本の子の様子（2026-12-01）。
#[derive(Clone, Copy, Debug)]
struct ChildView {
    /// そのタスクの Ring 3 のスロット。
    slot: usize,
    /// 子が居るか（前景の系統は深さ 2 以上、切り離しは深さ 1 以上）。
    is_child: bool,
    /// 主スレッドのタスクの状態。
    state: TaskState,
}

/// Ctrl+C を届ける、カーネルで待っている子のスロットを選ぶ（純粋な論理。2026-12-01）。**子のどれかが走れる（`Ready`）なら
/// `None`**——畳む形に任せる。そうでなければ、待っていてキーボードを待っていない子を、前景から（`detached_first` なら
/// 切り離しから）選ぶ。
fn choose_waiting_child(
    foreground: ChildView,
    detached: &[ChildView],
    detached_first: bool,
) -> Option<usize> {
    let children = || {
        core::iter::once(&foreground)
            .chain(detached.iter())
            .filter(|child| child.is_child)
    };
    // **直す前の形（走れる子を見ない）は、全検査の破壊テストにしない**——落ちるのはティックがアイドルに当たったときだけで、
    // 確率でしか捕まらない。判断はホストのテスト（`ctrl_c_waits_for_the_fold_while_a_child_can_run`）が固定する。
    if children().any(|child| child.state == TaskState::Ready) {
        return None;
    }
    let reaches = |child: &&ChildView| child.is_child && interrupt_reaches(child.state);
    let from_foreground = core::iter::once(&foreground)
        .find(reaches)
        .map(|child| child.slot);
    let from_detached = detached.iter().find(reaches).map(|child| child.slot);
    if detached_first {
        from_detached.or(from_foreground)
    } else {
        from_foreground.or(from_detached)
    }
}

/// その状態の主スレッドに Ctrl+C を届けるか（純粋な論理。2026-11-06）。**待っていて、待ちの理由にキーボードが無いときだけ真。**
fn interrupt_reaches(state: TaskState) -> bool {
    matches!(state, TaskState::Waiting(set) if !set.contains(Wait::Keyboard))
}

/// 足した 1 本（切り離しの 0 本目）の添字（W1-c-4。`init` の判定行に出す）。
pub const fn ring3_task_index() -> usize {
    RING3_TASK
}

/// 遠征の最中に切り替えで出た回数、タスクごと（W1-c-4 の計測）。
///
/// **2 本が同時に進んだことの観測である。** **出る側のタスクの深さの欄が 0 でないときに数える**
/// ——**そのタスクは Ring 3 に居るか、Ring 3 から入ったカーネルの中に居る。**
/// **既定の起動では 0 のままである**（遠征の最中に切り替えが起きない）。
static SWITCHES_OUT_OF_EXCURSION: [AtomicU64; TASK_COUNT] =
    [const { AtomicU64::new(0) }; TASK_COUNT];

/// 切り替えが CR3 を載せ替えた回数（W1-c-4 の計測。`docs/wayland-inventory.md` の #5）。
static PAGE_TABLE_ROOT_LOADS_ON_SWITCH: AtomicU64 = AtomicU64::new(0);

/// BSP 用アイドルタスクが `hlt` した回数（W2-c-1 の計測）。
///
/// **W2-c-1 では 0 のままである**——**誰も待たないので、アイドルが選ばれない。**
/// **0 を先に記録しておくと、W2-c-2 の主張が「1 以上である」ではなく
/// 「0 から 1 以上へ変わった」になる**（運用者の指摘。2026-09-16）。
static IDLE_HALTS: AtomicU64 = AtomicU64::new(0);

/// 切り替えが BSP 用アイドルを選んだ回数（W2-c-1 の計測）。**こちらも W2-c-1 では 0 である。**
static IDLE_SELECTIONS: AtomicU64 = AtomicU64::new(0);

/// BSP 用アイドルが `hlt` した回数（W2-c-1）。
pub fn idle_halts() -> u64 {
    IDLE_HALTS.load(Ordering::Relaxed)
}

/// 切り替えが BSP 用アイドルを選んだ回数（W2-c-1）。
pub fn idle_selections() -> u64 {
    IDLE_SELECTIONS.load(Ordering::Relaxed)
}

/// タスク `task` が遠征の最中に切り替えで出た回数（W1-c-4）。
pub fn switches_out_of_excursion(task: usize) -> u64 {
    SWITCHES_OUT_OF_EXCURSION
        .get(task)
        .map_or(0, |count| count.load(Ordering::Relaxed))
}

/// 切り替えが CR3 を載せ替えた回数（W1-c-4）。
pub fn page_table_root_loads_on_switch() -> u64 {
    PAGE_TABLE_ROOT_LOADS_ON_SWITCH.load(Ordering::Relaxed)
}

/// 出る側が遠征の最中なら数える（W1-c-4）。**`schedule_switch` のフレームを広げないため、別の関数にしてある。**
#[inline(never)]
fn count_switch_out_of_excursion(current: usize) {
    if scheduler::excursion_depth(current) != 0 {
        SWITCHES_OUT_OF_EXCURSION[current].fetch_add(1, Ordering::Relaxed);
    }
}

/// 足した 1 本のカーネルスタックの大きさ（W1-c-4）。
///
/// **読み込みと `spawn` をこのスタックの上で行う**——**`init` がメインのカーネルスタックの上で行う
/// ことと同じである。** **ワーカーの 16 KiB では足りない見込みで、64 KiB から始めて測る**
/// （終わりに高水位の行を出す）。
const RING3_TASK_STACK_SIZE: usize = 64 * 1024;

/// 足した 1 本のスタック（ガードページ + スタック本体。W1-c-4）。**[`WorkerStack`] と同じ作りである。**
///
/// **既定の起動にも置く（`ADR-0063` の (a)。2026-09-18）。** **W1-c-4 では `concurrent-test` の構成にだけ
/// 置き、「既定の起動に 68 KiB の `.bss` とガードページを足さない」としていた。** **パイプの `|` が
/// 2 本を同時に走らせるので、既定の起動へ出した。** **登録はしない**——**起動するのは
/// [`start_ring3_task`] を呼んだときだけで、それまで `pick_next` は選ばない（`Uninitialized`）。**
#[repr(C, align(4096))]
struct Ring3TaskStack {
    guard: [u8; GUARD_SIZE],
    stack: [u8; RING3_TASK_STACK_SIZE],
}

///
/// **2026-11-30 から、切り離しのタスクの本数（[`DETACHED_TASKS`]）だけ並べる。** 1 本なら以前と同じ大きさである。
static mut RING3_TASK_STACKS: [Ring3TaskStack; DETACHED_TASKS] = [const {
    Ring3TaskStack {
        guard: [0; GUARD_SIZE],
        stack: [0; RING3_TASK_STACK_SIZE],
    }
}; DETACHED_TASKS];

/// 切り離しの `index` 本目のスタックの (ガードページ先頭, スタック頂点)（W1-c-4。2026-11-30 から番号を受ける）。
///
/// 範囲外の `index` では止まる。
fn ring3_task_stack_bounds(index: usize) -> (VirtAddr, VirtAddr) {
    assert!(
        index < DETACHED_TASKS,
        "detached task {index} is outside the {DETACHED_TASKS} detached task(s)"
    );
    // 静的変数のアドレスを取るだけで、読み書きはしない（`addr_of!` は `static mut` でも `unsafe` を要さない）。
    let base = addr_of!(RING3_TASK_STACKS) as u64
        + (index * core::mem::size_of::<Ring3TaskStack>()) as u64;
    let guard = VirtAddr::new(base).expect("a .bss address is canonical");
    let top = VirtAddr::new(base + GUARD_SIZE as u64 + RING3_TASK_STACK_SIZE as u64)
        .expect("the ring3 task stack stays within the canonical range");
    (guard, top)
}

/// スレッドのタスクの池のスタック（M3a。`ADR-0085` の決定 2）。**[`Ring3TaskStack`] と同じ作りで、池の数だけ並べる。**
///
/// **既定の起動に置く**（足した 1 本と同じ）。**登録はするが起こさない**——起こすのは `clone` の入口を入れる段からで、
/// それまで `pick_next` は選ばない（`Uninitialized`）。
static mut THREAD_TASK_STACKS: [Ring3TaskStack; THREAD_TASKS] = [const {
    Ring3TaskStack {
        guard: [0; GUARD_SIZE],
        stack: [0; RING3_TASK_STACK_SIZE],
    }
}; THREAD_TASKS];

/// 池の `index` 本目のスタックの (ガードページ先頭, スタック頂点)（M3a）。
fn thread_task_stack_bounds(index: usize) -> (VirtAddr, VirtAddr) {
    assert!(
        index < THREAD_TASKS,
        "thread task {index} is outside the pool of {THREAD_TASKS}"
    );
    // 静的変数のアドレスを取るだけで、読み書きはしない（`addr_of!` は `static mut` でも `unsafe` を要さない）。
    let base = addr_of!(THREAD_TASK_STACKS) as u64
        + (index * core::mem::size_of::<Ring3TaskStack>()) as u64;
    let guard = VirtAddr::new(base).expect("a .bss address is canonical");
    let top = VirtAddr::new(base + GUARD_SIZE as u64 + RING3_TASK_STACK_SIZE as u64)
        .expect("a thread task stack stays within the canonical range");
    (guard, top)
}

/// 池の `index` 本目のタスクの、登録のときの欄（M3a。2026-10-14）。**`Uninitialized` で、担当は BSP（`EMPTY_TASK` の既定。
/// `ADR-0085` の決定 5）、RSP0 はカーネルスタック頂点（W1-c-3c の 0 の関所）。** 起動の登録（`setup_tasks`）と刈り取り
/// （[`reap_thread_task`]）の両方がこれを使う——刈り取りが欄を別に組み立てると、担当が登録と違う形を作れてしまう。
fn registered_thread_task(index: usize) -> Task {
    let (guard, top) = thread_task_stack_bounds(index);
    Task {
        stack_top: top.as_u64(),
        stack_bottom: guard.as_u64() + GUARD_SIZE as u64,
        kernel_entry_stack_top: top.as_u64(),
        state: TaskState::Uninitialized,
        ..EMPTY_TASK
    }
}

/// 池の `index` 本目のカーネルスタックの (下端, 上端)（M3a。ガードページを除く）。**池のタスクが Ring 3 に居る間の
/// RSP0 の先で、切り替えの検算とカーネル入場のスタックの確かめが、この範囲を見る**（`ring3::excursion_stack_range_for`）。
///
/// 範囲外の `index` では止まる。
pub fn thread_task_stack_range(index: usize) -> (u64, u64) {
    let (guard, top) = thread_task_stack_bounds(index);
    (guard.as_u64() + GUARD_SIZE as u64, top.as_u64())
}

/// 切り離しのタスクのガードページの名前（起動ログの行。2026-11-30）。**切り離しの本数と同じ長さである**——本数を変えて
/// ここを足し忘れると、型が合わずにコンパイルが落ちる。0 本目は以前の名前のままである。
const RING3_GUARD_NAMES: [&str; DETACHED_TASKS] = [
    "the ring3 task guard page",
    "the detached task 1 guard page",
    "the detached task 2 guard page",
];

/// 池のガードページの名前（起動ログの行と、ページフォルトの名指しに使う）。**池の数と同じ長さである。**
const THREAD_GUARD_NAMES: [&str; THREAD_TASKS] = [
    "the thread task 0 guard page",
    "the thread task 1 guard page",
    "the thread task 2 guard page",
    "the thread task 3 guard page",
];

/// 切り離しのタスクごとの世代（`ADR-0063` の (b2)。2026-11-30 からタスクごと）。**起動するたびに 1 つ進む。**
static RING3_TASK_GENERATIONS: [AtomicU64; DETACHED_TASKS] =
    [const { AtomicU64::new(0) }; DETACHED_TASKS];

/// 切り離しの子を起こしたプログラム（[`program_id`]。2026-12-13。`ADR-0063` の Addendum）。**起動のときに据え、そのプログラムが
/// 待たずに終わったら [`NOBODY_WAITS`] にする**（[`forget_children_of`]）。
static DETACHED_PARENTS: [AtomicU64; DETACHED_TASKS] =
    [const { AtomicU64::new(NOBODY_WAITS) }; DETACHED_TASKS];

/// 誰も待たない子の印（[`DETACHED_PARENTS`]）。**終わったら、次に枠を選ぶときに回収する**（[`free_detached_slot`]）。
const NOBODY_WAITS: u64 = u64::MAX;

/// Ring 3 のプログラムを指す値（2026-12-13）。**スロットと遠征の深さで決まる**——同じスロットで同時に走るプログラムは、深さが
/// 違う（入れ子の `spawn`）。`init` がカーネルの文脈から起こすときは `(0, 0)` である。値はプログラムが終わると使い回されるので、
/// 終わるときに子の控えから外す（[`forget_children_of`]）。
pub const fn program_id(slot: usize, depth: usize) -> u64 {
    ((slot as u64) << 8) | depth as u64
}

/// 今走っているプログラムを指す値（[`program_id`]）。システムコールの中と、`init` のカーネルの文脈から呼ぶ。
pub fn current_program_id() -> u64 {
    program_id(
        crate::arch::x86_64::current_excursion_slot(),
        crate::arch::x86_64::excursion_depth(),
    )
}

/// 切り離しの枠が空いていなかった理由（[`free_detached_slot`]。2026-12-13）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotRefusal {
    /// 枠は、走っている子か、呼んだプログラム自身がまだ待っていない子で埋まっている（シェルの `|` の段が多すぎる形）。
    /// `SYS_SPAWN_DETACHED` は `-EAGAIN` を返す。
    Busy,
    /// 枠のどれかを、ほかのプログラムがまだ待っていない、終わった子が埋めている。`SYS_SPAWN_DETACHED` は `-EBUSY` を返す。
    NotWaitedFor,
}

/// 回収されていない子が居るために、起動するのを断った回数（`ADR-0063` の (b2) の計測）。
///
/// **本番では 0 である。** **0 でなければ、誰も待たずに終わった子が残っている**
/// ——**2 本目が二度と起動できない形なので、詰まったときの理由になる**（運用者の指摘）。
static UNREAPED_REFUSALS: AtomicU64 = AtomicU64::new(0);

/// 回収されていない子が居るために断った回数（`ADR-0063` の (b2)）。
pub fn unreaped_refusals() -> u64 {
    UNREAPED_REFUSALS.load(Ordering::Relaxed)
}

/// 回収されていない子が居るか（`ADR-0063` の (b2) の計測）。**切り離しのタスクのどれか 1 本でも `Finished` なら真。**
pub fn has_unreaped_child() -> bool {
    (0..DETACHED_TASKS).any(|index| scheduler::state(detached_task(index)) == TaskState::Finished)
}

/// 切り離しのタスクのハンドル（`ADR-0063` の (b2)）。**下の 8 ビットがスロット、その上が世代である。**
///
/// # 世代つきにする理由
///
/// **スロット番号そのものをハンドルにすると、終わった子のハンドルで次の子を待てる。**
/// **世代を上の桁へ載せておけば、待つ側の世代が合わないことで分かる**——**`-ECHILD` になる。**
/// **終わった後の二重待ちも同じ返り値になる。**
pub fn ring3_task_handle(slot: usize, generation: u64) -> u64 {
    (generation << 8) | slot as u64
}

/// そのスロットの切り離しのタスクの、いまのハンドル（`ADR-0063` の (b2)）。**切り離しのスロットでなければ止まる。**
pub fn current_ring3_task_handle(slot: usize) -> u64 {
    assert!(is_detached_slot(slot), "slot {slot} is not a detached slot");
    ring3_task_handle(
        slot,
        RING3_TASK_GENERATIONS[slot - 1].load(Ordering::Relaxed),
    )
}

/// 起こせる切り離しのスロットを選ぶ（2026-11-30。以前は [`start_ring3_task`] の頭で、1 本だけを見ていた）。
///
/// **スロットの順に見て、最初の `Uninitialized` を返す。** 選ぶだけで、タスクの欄は変えない——呼び手（`userland::start_detached`）
/// が依頼をそのスロットの置き場へ書いてから [`start_ring3_task`] を呼ぶ。**BKL の内側で呼ぶ**ので、その間に別の者が同じスロットを
/// 選ぶことは無い。
///
/// 起こせるスロットが無ければ `None` を返し、名指しの行を出す。**`[ERROR]` は付けない**（2026-12-12）——切り離しが 1 本だった
/// ころは、空きが無いのは「誰かが回収を忘れた」ときだけだったが、本数を増やした今は、パイプラインの段が多すぎると、走っている段と、
/// 終わったがまだ回収されていない段とで埋まる。シェルはこの後に `-EAGAIN` を受けて断り、起こした段を待って回収する。回収前の子が
/// 居たときは、断った回数を数える（`UNREAPED_REFUSALS`。`concurrent-test` の判定が読む）。
///
/// # 誰も待たない子は、ここで回収する（2026-12-13）
///
/// **起こしたプログラムが待たずに終わった子（[`forget_children_of`]）が `Finished` なら、その枠を `Uninitialized` へ戻して選ぶ。**
/// 以前は誰も回収しないので、枠が起動し直すまで埋まったままだった（ZEIKOS-359）。**「全部 BSP」に依っている**——`Finished` の
/// タスクは二度と選ばれず、この関数が走っている間は走っていないので、枠を使い直してよい（待つ入口の回収と同じ前提。
/// [`finish_threads_of_slot`] の doc）。
///
/// `caller` は起動を頼んだプログラム（[`program_id`]）。断るときの理由を分けるのに使う——呼んだプログラム自身の、まだ待っていない
/// 子で埋まっているなら [`SlotRefusal::Busy`]、ほかのプログラムの、終わったのに待たれていない子が居るなら
/// [`SlotRefusal::NotWaitedFor`]。
pub fn free_detached_slot(caller: u64) -> Result<usize, SlotRefusal> {
    // **選んで回収するまでを、割り込みを止めて一続きにする**（2026-12-13）。`init` の文脈（IF=1、BKL なし）から呼ばれ、
    // 控え（`DETACHED_PARENTS`）は、BKL を持たない後始末（[`forget_children_of`]）も書く。「全部 BSP」なので、割り込みを
    // 止めれば、ほかのタスクが間に入らない（待つ入口の回収と同じ形）。
    let _no_switch = common::critical::InterruptGuard::enter();
    let mut unreaped = 0usize;
    let mut not_waited_for = 0usize;
    let mut running = 0usize;
    for (index, parent) in DETACHED_PARENTS.iter().enumerate() {
        let parent = parent.load(Ordering::Relaxed);
        match scheduler::state(detached_task(index)) {
            TaskState::Uninitialized => return Ok(index + 1),
            TaskState::Finished if parent == NOBODY_WAITS => {
                collect_finished_task(index);
                serial_line(format_args!(
                    "task: collected the ended child on detached slot {} that nobody waited for",
                    index + 1
                ));
                return Ok(index + 1);
            }
            TaskState::Finished => {
                unreaped += 1;
                if parent != caller {
                    not_waited_for += 1;
                }
            }
            _ => running += 1,
        }
    }
    if unreaped > 0 {
        UNREAPED_REFUSALS.fetch_add(1, Ordering::Relaxed);
    }
    serial_line(format_args!(
        "task: every detached task is in use ({running} running, {unreaped} ended but not reaped yet, \
         {not_waited_for} of them by another program); start refused"
    ));
    Err(if not_waited_for > 0 {
        SlotRefusal::NotWaitedFor
    } else {
        SlotRefusal::Busy
    })
}

/// 待たずに終わったプログラムの、切り離しの子を「誰も待たない」にする（2026-12-13。`ADR-0063` の Addendum）。**印を付けた数を
/// 返す。** 終わった子は、次に枠を選ぶときに回収される（[`free_detached_slot`]）。Linux は親が終わると子を `init` へ付け替え、
/// `init` が待つ（`kernel/exit.c` の `forget_original_parent`）。ZeikOS の切り離しの子を待つ者は居ないので、カーネルが回収する。
///
/// 呼ぶのは、プログラムが終わった後の `spawn` の後始末である（`crate::userland`）。終わり方（`exit`・例外・Ctrl+C）を問わない。
pub fn forget_children_of(parent: u64) -> usize {
    // **読んで印を付けるまでを、割り込みを止めて一続きにする**（2026-12-13）。呼ぶ後始末は BKL を持たない（`SYS_SPAWN` は
    // 子を走らせる前に解き、切り離しのタスクは初めから持たない。切り離しのタスクでは IF=1）。間に枠が回収されて別の親の子が
    // 入ると、その子に印を付けてしまう。「全部 BSP」なので、割り込みを止めれば足りる（[`free_detached_slot`] と同じ形）。
    let _no_switch = common::critical::InterruptGuard::enter();
    let mut forgotten = 0;
    for (index, recorded) in DETACHED_PARENTS.iter().enumerate() {
        if recorded.load(Ordering::Relaxed) != parent
            || scheduler::state(detached_task(index)) == TaskState::Uninitialized
        {
            continue;
        }
        recorded.store(NOBODY_WAITS, Ordering::Relaxed);
        forgotten += 1;
        serial_line(format_args!(
            "task: the child on detached slot {} lost its parent, which ended without waiting; it is collected after it ends",
            index + 1
        ));
    }
    forgotten
}

/// 切り離しのタスクを起動する（W1-c-4。`ADR-0063` の (b2) で作り直した。2026-11-30 からスロットを受ける）。
///
/// **呼ぶのは `userland::start_detached` だけで、スロットは [`free_detached_slot`] が選んだものである。** **起動できたら
/// ハンドルを返す。**
///
/// # 回収してから起こす
///
/// **終わった子を回収していなければ断る**（`Finished` のまま残っている形）。**黙って上書きすると、
/// 使い終わったスタックの上に次の文脈を積むことになる。** **回収は待つ入口が行う**
/// （`userland::wait_for_ring3_task`）。**走っている最中も断る**——**1 つのスロットのタスクは 1 本だけである。**
/// 選んだ後に欄が変わっていることは BKL の内側では無いが、変わっていたら断る（選び直しはしない）。
///
/// **W1-c-4 では「1 回しか起こせない」で、2 回目は止めていた。** **`|` が 2 回打たれるので、
/// 回収してから起こす形へ変えた。**
///
/// `parent` は起こしたプログラム（[`program_id`]）で、`DETACHED_PARENTS` に控える。
pub fn start_ring3_task(slot: usize, parent: u64) -> Option<u64> {
    if !is_detached_slot(slot) {
        serial_line(format_args!(
            "[ERROR] task: slot {slot} is not a detached slot; start refused"
        ));
        return None;
    }
    let index = slot - 1;
    let task = detached_task(index);
    match scheduler::state(task) {
        TaskState::Uninitialized => {}
        TaskState::Finished => {
            UNREAPED_REFUSALS.fetch_add(1, Ordering::Relaxed);
            serial_line(format_args!(
                "[ERROR] task: the ring3 task (index {task}) still holds a child that \
                 nobody reaped; start refused"
            ));
            return None;
        }
        other => {
            serial_line(format_args!(
                "[ERROR] task: the ring3 task (index {task}) is already running \
                 ({other:?}); start refused"
            ));
            return None;
        }
    }
    let generation = RING3_TASK_GENERATIONS[index].fetch_add(1, Ordering::Relaxed) + 1;
    DETACHED_PARENTS[index].store(parent, Ordering::Relaxed);
    let (guard, top) = ring3_task_stack_bounds(index);
    let bottom = guard.as_u64() + GUARD_SIZE as u64;
    // **高水位を測るために目印で埋める**（`crate::arch::x86_64::stack::KERNEL_STACK_FILL`。**文脈を積む前である**）。
    // SAFETY: このスロットのタスクのスタック本体の全体で、ガードページは含まない。タスクは上で `Uninitialized` と確かめた
    // ので、まだ誰も乗っていない（ほかのスロットのタスクは、別のスタック（[`RING3_TASK_STACKS`] の別の要素）に乗る）。
    unsafe {
        core::ptr::write_bytes(
            bottom as *mut u8,
            crate::arch::x86_64::KERNEL_STACK_FILL,
            RING3_TASK_STACK_SIZE,
        )
    };
    let entry = addr_of!(zeikos_ring3_task_body) as u64;
    // SAFETY: top はガードページを設けた静的スタック（このスロットの要素）の頂点で、まだ誰も使っていない。
    // 4KiB 境界（`align(4096)` の構造体の末尾。配列の要素も同じ境界に並ぶ）に載っている。
    let saved_stack_pointer = unsafe { build_initial_context(top, entry) };
    // **登録から `Ready` までを割り込みを止めて一続きにする**——**書きかけの欄を切り替えが読まないため。**
    let _no_switch = common::critical::InterruptGuard::enter();
    scheduler::init_task(
        task,
        Task {
            saved_stack_pointer,
            stack_top: top.as_u64(),
            stack_bottom: bottom,
            // **遠征に入っていないタスクの RSP0 はカーネルスタック頂点である**（W1-c-3c の 0 の関所）。
            kernel_entry_stack_top: top.as_u64(),
            state: TaskState::Ready,
            ring3_slot: slot,
            ..EMPTY_TASK
        },
    );
    Some(ring3_task_handle(slot, generation))
}

/// 切り離しのタスクを回収する（`ADR-0063` の (b2)）。**ハンドルのスロットのタスクを見る。**
///
/// **`Finished` かつハンドルが合えば、`Uninitialized` へ戻して真を返す**——**戻せば次の `|` で
/// 起動できる。** **合わなければ何もしない。**
///
/// 破壊テスト (`ADR-0063` の (b2), reap-does-not-reset): 戻さない。**次の起動が断られる**
/// ——**「回収してから起こす」の主張が落ちる。**
pub fn reap_ring3_task(handle: u64) -> bool {
    let Some(slot) = slot_of_handle(handle) else {
        return false;
    };
    let task = detached_task(slot - 1);
    if scheduler::state(task) != TaskState::Finished || !handle_is_current(handle) {
        return false;
    }
    collect_finished_task(slot - 1);
    true
}

/// 終わった切り離しのタスクを `Uninitialized` へ戻す（回収。2026-12-13）。待つ入口の回収（[`reap_ring3_task`]）と、誰も待たない子の
/// 回収（[`free_detached_slot`]）が呼ぶ。終わり方を読むのは待つ入口の側だけで、ここは読まない。
///
/// **回収でするのは、状態を戻すことだけである。** ほかの後片付けは、プログラムが終わった時点で済んでいる——アドレス空間とフレーム
/// （`crate::userland` の `spawn_with_loan` の中で、プログラムが終わったときに壊して返す）、スレッド（[`finish_threads_of_slot`]）、
/// 受け継ぐパイプの端（`crate::userland` の `run_detached_request` が、取られなかった端を返す）。終わり方の置き場
/// （`DETACHED_STATUS`）と依頼の置き場は、次の終わりと次の起動で上書きされる。カーネルスタックは静的の置き場である。回収まで
/// 残るのは、タスクの枠だけである。
///
/// 破壊テスト (`ADR-0063` の (b2), reap-does-not-reset): 戻さない。誰も待たない子の回収も、同じく戻さない。
fn collect_finished_task(index: usize) {
    #[cfg(not(feature = "reap-does-not-reset"))]
    scheduler::set_state(detached_task(index), TaskState::Uninitialized);
    #[cfg(feature = "reap-does-not-reset")]
    let _ = index;
}

/// そのハンドルが、そのスロットのいまの子のものか（`ADR-0063` の (b2)）。**切り離しのスロットを指さないハンドルは偽。**
///
/// **そのスロットが `Uninitialized` なら偽である**（2026-12-13）——回収した後と、一度も起こしていないスロットである。世代は
/// 起こすときに進み、回収では進まないので、世代だけを見ると、回収済みのハンドルと世代 0 のハンドルを「いまの子」と見て、
/// 待つ入口が永久に眠っていた（ZEIKOS-357）。
///
/// 破壊テスト (`ADR-0063` の (b2), wait-ignores-the-generation): 世代を見ない。
/// **終わった子のハンドルで、次の子を待てる形になる。**
pub fn handle_is_current(handle: u64) -> bool {
    let Some(slot) = slot_of_handle(handle) else {
        return false;
    };
    cfg!(feature = "wait-ignores-the-generation")
        || (handle == current_ring3_task_handle(slot)
            && scheduler::state(detached_task(slot - 1)) != TaskState::Uninitialized)
}

/// そのスロットの切り離しのタスクが Ring 3 の遠征に入っているか（W1-c-4。`init` と切り離しの入口が待つ）。
pub fn ring3_task_in_excursion(slot: usize) -> bool {
    is_detached_slot(slot) && scheduler::excursion_depth(detached_task(slot - 1)) != 0
}

/// そのスロットの切り離しのタスクが終わったか（W1-c-4。`init` と切り離しの入口が待つ）。
pub fn ring3_task_finished(slot: usize) -> bool {
    is_detached_slot(slot) && scheduler::state(detached_task(slot - 1)) == TaskState::Finished
}

extern "C" {
    /// 足した 1 本の入口（`global_asm!`）。偽 `IrqContext` の RIP が指す。
    static zeikos_ring3_task_body: u8;
}

// 足した 1 本の入口（W1-c-4）。**`call` で Rust へ入る**——**`iretq` した直後の RSP はスタック頂点
// （16 の倍数）で、`call` が戻りアドレスを積むと、呼ばれた側の入口で 16 の倍数 - 8 になる**（System V の約束）。
// **戻らない。** 戻ったら `ud2` で落とす。
core::arch::global_asm!(
    ".section .text",
    ".p2align 4",
    ".globl zeikos_ring3_task_body",
    "zeikos_ring3_task_body:",
    "  call {body}",
    "  ud2",
    body = sym ring3_task_main,
);

/// 足した 1 本の本体（W1-c-4）。**依頼された 1 本を走らせ、終わったら二度と選ばれない。**
extern "sysv64" fn ring3_task_main() -> ! {
    // **アセンブリから入る入口なので、先に入り方の決まりを確かめる**（2026-09-28）。
    crate::arch::x86_64::check_entry_stack_alignment("ring3_task_main");
    // **自分がどの切り離しのタスクかを、今のタスクの添字から引く**（2026-11-30。以前は 1 本だけだった）。
    let task = current_index();
    let Some(index) = detached_index_of(task) else {
        serial_line(format_args!(
            "[ERROR] task: ring3_task_main ran on task {task}, which is not a detached task; halting"
        ));
        common::arch::x86_64::halt_forever();
    };
    let slot = index + 1;
    crate::userland::run_detached_request();
    let used = ring3_task_stack_high_water(index);
    serial_line(format_args!(
        "task: the ring3 task (index {task}) used {used} of {RING3_TASK_STACK_SIZE} byte(s) \
         of its kernel stack ({}%); the page below it is a guard page",
        used * 100 / RING3_TASK_STACK_SIZE
    ));
    // **半分を越えたら止める**——**遠征スタックの線（`ring3::excursion_stack_within_budget`）と同じ考え方である**
    // （あちらの線は、2026-10-06 に 4 分の 3 へ移した。こちらは実測が 39% なので、半分のままにしてある）。
    // **大きさは測って決めた**（W1-c-4。**26,088 バイトで 39%。32 KiB だと 80% になる**）。
    if used * 2 > RING3_TASK_STACK_SIZE {
        serial_line(format_args!(
            "[ERROR] task: the ring3 task used more than half of its kernel stack ({used} of \
             {RING3_TASK_STACK_SIZE}); decide the size again with a measurement; halting"
        ));
        common::arch::x86_64::halt_forever();
    }
    let handle = current_ring3_task_handle(slot);
    {
        // **BKL を持って書く（M3a。2026-10-13）。** 以前は BKL の外（IF=1）で書いていた。同じ CPU（BSP）の上なので
        // 実害は無かったが（`ADR-0085` の「全部 BSP」の一覧）、`wake_tasks_waiting_on` の契約（BKL の内側）に合わせ、
        // スレッドの終わりも同じ形で書くので、持つ形に揃えた。
        let _bkl = crate::bkl::acquire(crate::bkl::KernelEntry::SteadyLoop);
        // **欄を `Finished` にしてから起こす（`ADR-0063` の (b2)）**——**起こしてから書くと、
        // 起きた親がまだ `Finished` でない欄を読む。**
        scheduler::set_state(task, TaskState::Finished);
        // 破壊テスト (`ADR-0063` の (b2), finish-does-not-wake): 起こさない。**親が永久に待つ。**
        #[cfg(not(feature = "finish-does-not-wake"))]
        wake_tasks_waiting_on(Wait::Child { handle });
    }
    loop {
        yield_now();
    }
}

/// 切り離しの `index` 本目のカーネルスタックの高水位（W1-c-4）。**底から目印でない最初の位置を探す。**
fn ring3_task_stack_high_water(index: usize) -> usize {
    let (guard, _) = ring3_task_stack_bounds(index);
    let bottom = (guard.as_u64() + GUARD_SIZE as u64) as *const u8;
    for offset in 0..RING3_TASK_STACK_SIZE {
        // SAFETY: `offset` はスタック本体の中である。読み取りのみ。
        if unsafe { bottom.add(offset).read_volatile() } != crate::arch::x86_64::KERNEL_STACK_FILL {
            return RING3_TASK_STACK_SIZE - offset;
        }
    }
    0
}

// ---------------------------------------------------------------------------------------------
// 池のスレッドのタスクの運用（M3a。2026-10-14。`ADR-0085` の決定 2・3・5・8）
// ---------------------------------------------------------------------------------------------

/// 池のタスクの世代（`ADR-0085` の決定 8）。**刈り取るたびに 1 つ進む。** tid の上の桁になるので、終わったスレッドの
/// tid は使い回されない。
static THREAD_GENERATIONS: [AtomicU64; THREAD_TASKS] = [const { AtomicU64::new(0) }; THREAD_TASKS];

/// `CLONE_CHILD_CLEARTID` のアドレス、池のタスクごと（`ADR-0085` の決定 1 の `tid_address`。順の 4 から前倒しした）。
/// **0 なら無い。** スレッドの `exit` がそこへ 0 を書く（`crate::syscall`）。刈り取りで 0 へ戻す。
static THREAD_TID_ADDRESSES: [AtomicU64; THREAD_TASKS] =
    [const { AtomicU64::new(0) }; THREAD_TASKS];

/// 池が尽きて `clone` を断った回数（計測。本番の起動では 0）。
static POOL_EXHAUSTED_REFUSALS: AtomicU64 = AtomicU64::new(0);

/// 刈り取った池のタスクの延べ本数（計測）。
static THREADS_REAPED: AtomicU64 = AtomicU64::new(0);

/// 主スレッドの tid（`getpid` と同じ 1。`ADR-0085` の決定 8）。
pub const MAIN_THREAD_TID: u64 = 1;

/// 池の `index` 本目のタスクの、世代 `generation` での tid（`ADR-0085` の決定 8）。
///
/// **`2 + 池の番号 + THREAD_TASKS × 世代`**——1 にはならず（主スレッド）、同じ池のタスクでも世代が違えば別の値になる。
pub const fn thread_tid_for(index: usize, generation: u64) -> u64 {
    2 + index as u64 + THREAD_TASKS as u64 * generation
}

/// 池の `index` 本目のタスクの、今の tid。
pub fn thread_tid(index: usize) -> u64 {
    thread_tid_for(index, THREAD_GENERATIONS[index].load(Ordering::Relaxed))
}

/// 今走っているタスクが池のタスクなら、その池の番号。
pub fn current_thread_index() -> Option<usize> {
    current_index_if_any()
        .filter(|task| is_thread_task(*task))
        .map(|task| task - THREAD_TASK_FIRST)
}

/// 今走っているスレッドの tid（`gettid`）。**池のタスクなら自分の tid、ほかは 1。**
pub fn current_tid() -> u64 {
    current_thread_index().map_or(MAIN_THREAD_TID, thread_tid)
}

/// 池の `index` 本目のタスクの `CLONE_CHILD_CLEARTID` のアドレス（0 なら無い）。
pub fn thread_tid_address(index: usize) -> u64 {
    THREAD_TID_ADDRESSES[index].load(Ordering::Relaxed)
}

/// 池の `index` 本目のタスクの `CLONE_CHILD_CLEARTID` のアドレスを据える（`clone` と、池のタスクからの `set_tid_address`）。
pub fn set_thread_tid_address(index: usize, address: u64) {
    THREAD_TID_ADDRESSES[index].store(address, Ordering::Relaxed);
}

/// スロット `slot` のプロセスに属する、生きている（`Uninitialized` でない）池のタスクの数。
pub fn live_threads_in_slot(slot: usize) -> usize {
    (0..THREAD_TASKS)
        .filter(|index| {
            let task = THREAD_TASK_FIRST + index;
            // **`Finished`（終わったが reap される前）は数えない**（2026-10-16）。二度と走らないので、`spawn` の
            // 「残ったスレッドが子の表を見てしまう」は起きない。数えると、スレッドを `join` した後の `spawn` が
            // 次の `clone` まで `-EAGAIN` になる（reap は次の `clone` とプロセスの終わりでしか起きない）。
            !matches!(
                scheduler::state(task),
                TaskState::Uninitialized | TaskState::Finished
            ) && scheduler::ring3_slot(task) == slot
        })
        .count()
}

/// スロット `slot` のプロセスに、tid が `tid` の生きているスレッドが居るか（`tkill` の相手）。
pub fn slot_has_live_thread_with_tid(slot: usize, tid: u64) -> bool {
    (0..THREAD_TASKS).any(|index| {
        let task = THREAD_TASK_FIRST + index;
        scheduler::state(task) != TaskState::Uninitialized
            && scheduler::ring3_slot(task) == slot
            && thread_tid(index) == tid
    })
}

/// 入れ子の `spawn` を断る理由（`ADR-0085` の決定 3）。**スレッドを持つプロセスは、M3a の間は子を起こせない。**
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnRefusal {
    /// 池のタスク（スレッド）が `spawn` を打った。入れ子の子は打った側のタスクの上で走るので、スレッドの上では起こさない。
    FromThread {
        /// 池の番号。
        index: usize,
    },
    /// 主スレッドが打ったが、同じスロットに生きているスレッドが居る。入れ子の子はスロットの欄を入れ替えるので、残った
    /// スレッドが子の表を見てしまう。
    ThreadsAlive {
        /// 生きているスレッドの数。
        count: usize,
    },
}

/// 今のタスクからの `spawn`（切り離しとパイプの形も）を、スレッドのために断るか（`ADR-0085` の決定 3）。**断るなら理由。**
pub fn spawn_refusal_for_threads(slot: usize) -> Option<SpawnRefusal> {
    if let Some(index) = current_thread_index() {
        return Some(SpawnRefusal::FromThread { index });
    }
    match live_threads_in_slot(slot) {
        0 => None,
        count => Some(SpawnRefusal::ThreadsAlive { count }),
    }
}

/// 池のタスクを起こす依頼（`clone` の入口が作る）。
pub struct ThreadStart<'a> {
    /// 最初に Ring 3 へ入る文脈（親の文脈のコピー。`arch` が作る。共通の側は中身を読まない）。
    pub image: &'a crate::arch::x86_64::IrqContext,
    /// 渡されたユーザースタック（起動ログの行に出すだけ。文脈の中にも同じ値が在る）。
    pub user_stack: u64,
    /// TLS（FS の基底）。`arch` の `is_allowed_user_segment_base` を通ったアドレスであること。
    pub tls: u64,
    /// `CLONE_CHILD_CLEARTID` のアドレス（0 なら無い）。
    pub tid_address: u64,
}

/// 池のタスクを起こせなかった理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadStartError {
    /// 池が尽きている（`clone` は `-EAGAIN`。`ADR-0085` の決定 2）。
    PoolExhausted,
}

/// 池のタスクを 1 本起こす（M3a。`ADR-0085` の決定 2）。**起こせたら (池の番号, tid)。**
///
/// # 形（案 A。3 段目の設計）
///
/// 最初の文脈は、親の文脈のコピーし（RAX=0、RSP=渡されたスタック、CS/SS=ユーザー）を池のカーネルスタックの上端に
/// 積んだものである。**最初の切り替えで復元経路（pop 15 本 → `iretq`）が直に Ring 3 へ落とす**——`run_excursion` の枠は
/// 無く、回復点も無い。RSP0 は自分のカーネルスタックの上端で、Ring 3 からの入場はそこへ積む。
///
/// # 欄の意味
///
/// - `excursion_depth` は属するプロセスの深さ（親が `clone` を打ったときの深さ）で、`ring3` 側の `ExcursionState::depth`
///   と同じ値である（プロセスの表を親と同じ欄で引くため。切り替えの検算は、池のタスクなら深さに依らず自分のカーネル
///   スタックを期待する——`ring3::excursion_stack_range_for`）。
/// - `page_table_root` は親の値のコピーし（決定 1 の「スレッド（コピー）」）。
/// - `owner` は登録のまま（BSP）で、**親の `owner` と今の CPU に一致することをここで確かめる**（決定 5。`ran_on` の
///   前提。違えば名指しして止まる——本番では起きない）。
/// - `ring3_slot` は親のスロット（プロセスの表はスロットで共有する）。
///
/// # 呼ぶ条件
///
/// `clone` の入口（`crate::syscall`）が、BKL の内側（IF=0）で呼ぶ。**共有の資源に触れる前に断る**——池が尽きていれば、
/// ここは何も書かずに `PoolExhausted` を返す。**`Finished` のまま残っている池のタスクは、先に刈り取る**（遅延の刈り取り。
/// プロセスの終わりでも刈り取るので、本番で残っているのは、主スレッドより先に終わったスレッドだけである）。
pub fn start_thread_task(start: ThreadStart<'_>) -> Result<(usize, u64), ThreadStartError> {
    for index in 0..THREAD_TASKS {
        if scheduler::state(THREAD_TASK_FIRST + index) == TaskState::Finished {
            reap_thread_task(index);
        }
    }
    let Some(index) = (0..THREAD_TASKS)
        .find(|index| scheduler::state(THREAD_TASK_FIRST + index) == TaskState::Uninitialized)
    else {
        POOL_EXHAUSTED_REFUSALS.fetch_add(1, Ordering::Relaxed);
        return Err(ThreadStartError::PoolExhausted);
    };
    let task = THREAD_TASK_FIRST + index;
    let parent = current_index();
    let owners = scheduler::owners();
    let cpu = common::percpu::cpu_id();
    // 破壊テスト (M3a の 3-2, thread-pool-owner-is-ap-test): 池のタスクの担当を AP にする。**下の検査が止める**
    // （`ADR-0085` の決定 5。スレッドは親と同じ CPU に居る）。
    #[cfg(not(feature = "thread-pool-owner-is-ap-test"))]
    let task_owner = owners[task];
    #[cfg(feature = "thread-pool-owner-is-ap-test")]
    let task_owner = AP_IDLE_TASK_OWNER;
    if task_owner != owners[parent] || task_owner != cpu {
        report_thread_owner_mismatch(task, task_owner, parent, owners[parent], cpu);
    }
    // 破壊テスト (M3a の 3-2, clone-no-settls-test): FS の基底を、渡された tls ではなく 0 にする。スレッドは自分の TLS を
    // 読めない（musl の `pthread_self` がアドレス 0 の近くを読む）。
    #[cfg(not(any(feature = "clone-no-settls-test", feature = "clone-shares-tls-test")))]
    let tls = start.tls;
    #[cfg(feature = "clone-no-settls-test")]
    let tls = 0;
    // 破壊テスト (2026-10-15, clone-shares-tls-test): 子の FS の基底を親の今の基底にする。子は親の TLS（musl の pthread の
    // 構造体と `thread_local!` の値）をそのまま読み書きする。**ここで読む MSR は、いつも親のものである**——`clone` の入口
    // （`bkl::acquire` は cli が先で、待つ間も割り込みを開けない）からここまでに切り替えは無く、切り替えの 1 点
    // （`schedule_switch` の `save_user_registers` と `restore_user_registers`）が FS の基底を控えて戻すので、どのタスクが
    // カーネルに居ても MSR はそのタスクの基底である（下の `save_user_registers_for_thread` が GS の基底を親のコピーに
    // するのと同じ前提）。
    #[cfg(feature = "clone-shares-tls-test")]
    let tls = crate::arch::x86_64::user_fs_base();
    let generation = THREAD_GENERATIONS[index].load(Ordering::Relaxed);
    let tid = thread_tid_for(index, generation);
    if tid > i32::MAX as u64 {
        report_thread_tid_overflow(index, generation, tid);
    }
    let slot = scheduler::ring3_slot(parent);
    let depth = crate::arch::x86_64::excursion_depth();
    debug_assert!(
        depth >= 1,
        "clone comes from ring 3, so the parent is inside an excursion"
    );
    let root = scheduler::page_table_root(parent);
    let (guard, top) = thread_task_stack_bounds(index);
    let bottom = guard.as_u64() + GUARD_SIZE as u64;
    // **高水位を測るために目印で埋める**（`start_ring3_task` と同じ。文脈を積む前である）。システムコールの入口は IF=0 で
    // 走るので、埋めるのもその中である（`spawn` が ELF を読み込むのと同じ区間）。
    // SAFETY: まだ誰も乗っていないスタック本体の全体で、ガードページは含まない（`Uninitialized` の池のタスク）。
    unsafe {
        core::ptr::write_bytes(
            bottom as *mut u8,
            crate::arch::x86_64::KERNEL_STACK_FILL,
            RING3_TASK_STACK_SIZE,
        )
    };
    // SAFETY: top はガードページを設けた静的スタックの頂点で、まだ誰も使っていない。4KiB 境界に載っている。
    // `image` は `arch` が作った、ユーザーの CS・SS を持つ文脈である。
    let saved_stack_pointer =
        unsafe { crate::arch::x86_64::build_initial_context_from_image(top, start.image) };
    // **ユーザーのレジスタの置き場を、親のコピーに TLS を入れたもので埋める**（`arch` の `UserRegisters`）。最初の切り替えが
    // これを載せる。
    // SAFETY: IF=0 かつ BKL の内側で、この配列に触るのは切り替えとここだけである。添字は `TASK_COUNT` 未満。`tls` は
    // 呼び手が `is_allowed_user_segment_base` を通している（契約）。
    unsafe {
        let areas = &mut *core::ptr::addr_of_mut!(USER_REGISTER_AREAS);
        crate::arch::x86_64::save_user_registers_for_thread(&mut areas[task], tls);
    }
    crate::arch::x86_64::prepare_thread_excursion_state(index, depth);
    set_thread_tid_address(index, start.tid_address);
    {
        // **登録から `Ready` までを割り込みを止めて一続きにする**（`start_ring3_task` と同じ）。
        let _no_switch = common::critical::InterruptGuard::enter();
        scheduler::init_task(
            task,
            Task {
                saved_stack_pointer,
                stack_top: top.as_u64(),
                stack_bottom: bottom,
                kernel_entry_stack_top: top.as_u64(),
                excursion_depth: depth,
                page_table_root: root,
                current_recovery: 0,
                state: TaskState::Ready,
                owner: task_owner,
                ring3_slot: slot,
                ..EMPTY_TASK
            },
        );
    }
    serial_line(format_args!(
        "thread: task {task} started as tid {tid} (pool index {index}, generation {generation}) for ring3 slot \
         {slot} at depth {depth}, owned by cpu {cpu} like its parent task {parent}; user stack {:#x}, tls {:#x}, \
         clear-tid address {:#x}",
        start.user_stack, start.tls, start.tid_address
    ));
    Ok((index, tid))
}

/// 今走っている池のタスクを `Finished` にする（スレッドの `exit`。`ADR-0085` の決定 3）。**池の番号を返す。**
///
/// **BKL の内側で呼ぶ**（`ring3_task_main` の終わりと同じ形。`wake_tasks_waiting_on` の契約）。`CLONE_CHILD_CLEARTID` の
/// 書きは呼び手（`crate::syscall`）が先に済ませ、書けたかを `cleared` で渡す。**起こす相手は、futex（次の課題）が
/// 入るまで居ない**——入ったら、ここで `Wait::Futex` を起こす。
///
/// 切り替えて戻らないのは [`park_finished_thread_task`] で、BKL を解いてから呼ぶ。
pub fn mark_current_thread_finished(status: u64, cleared: Option<u64>) -> usize {
    let index = current_thread_index().expect("only a thread task finishes this way");
    let task = THREAD_TASK_FIRST + index;
    debug_assert!(crate::bkl::held_by_this_cpu());
    scheduler::set_state(task, TaskState::Finished);
    serial_line(format_args!(
        "thread: tid {} (task {task}) exited with status {status}; the clear-tid address was {:#x} (0 written = {})",
        thread_tid(index),
        thread_tid_address(index),
        cleared.is_some()
    ));
    index
}

/// 池のスレッドのタスクが Ring 3 で例外を起こした（M3a の 3-1b。2026-10-14。`ADR-0085` の Addendum）。**戻らない。**
///
/// 記録はもう書かれている（`arch` の `record_and_fold` が、スレッドの置き場とプロセスのスロットの両方に）。ここでは、
/// プロセスを終わらせる印を立て（主スレッドが次のシステムコールの入口か戻りで見て、`Folded(ベクタ)` で出る。主スレッドが同じ
/// 例外で終わるときと同じ符号）、スレッドを `Finished` にして、切り替えて二度と戻らない。
///
/// # 例外の入口から切り替える（新しい道）
///
/// 例外の入口は BKL を取らない（`crate::bkl` の `NON_ACQUIRING_ENTRIES`）。**ここで `ThreadFault` として取り、欄を書いたら
/// 解いてから切り替える**——捨てる枠（例外の入口の文脈と、この関数の枠）に BKL のガードを残さない。IF=0（割り込みゲート）
/// なので、`yield_now` はソフトウェア割り込みでそのまま切り替えられる（`sys_read` の待ちと同じ）。
///
/// **捨てる枠に `Drop` の要るものが無い**——例外の入口（`exception_entry`）の局所は、文脈への参照・シリアル（`Drop` を持た
/// ない）・整数だけで、ロックのガード・`Box`・`Vec` は無い。この関数の局所は BKL のガード（解いてから切り替える）と整数だけ。
/// `park_finished_thread_task` が、BKL と `InterruptGuard` を持っていないことを `debug_assert!` で確かめる。
///
/// **呼ぶのは `arch` の `record_and_fold` だけである**（Ring 3 の例外で、置き場が池のタスクのとき。カーネルの中の例外は
/// 今までどおり止まる）。
///
/// 引数は CPU によらない名前で受ける（例外の番号・命令のアドレス・例外のアドレス）。行の文言は x86 の言葉のままである
/// （`arch` の側の記録と同じ名前で読めるように）——共通の側で数えるのはコードの語だけで、文言は数えない。
pub fn finish_thread_task_on_fault(
    index: usize,
    fault_number: u64,
    instruction_address: u64,
    fault_address: u64,
) -> ! {
    let bkl = crate::bkl::acquire(crate::bkl::KernelEntry::ThreadFault);
    crate::syscall::mark_process_ended_by_thread_fault();
    // **同じスロットの待っているタスクを、理由を問わず全部起こす**（[`wake_waiting_tasks_of_slot`]。2026-10-20 に futex の
    // 待ちだけから広げた）。主スレッドが `join` やパイプ・epoll で眠っていれば、起きて待ちの所で印を見て出る。本数は
    // `futex:` の行（futex の待ち）と、種類ごとの累計（`process_end_counts`）に入る。
    wake_waiting_tasks_of_slot(current_ring3_slot());
    let task = THREAD_TASK_FIRST + index;
    serial_line(format_args!(
        "thread: tid {} (task {task}) faulted in ring 3 (vector {fault_number}, rip {instruction_address:#x}, cr2 \
         {fault_address:#x}); the process ends as folded({fault_number}) at the main thread's next system call or tick",
        thread_tid(index)
    ));
    scheduler::set_state(task, TaskState::Finished);
    drop(bkl);
    park_finished_thread_task()
}

/// 池のスレッドのタスクが、プロセスを終わらせる印の立った状態でシステムコールの入口に居る（M3a の 3-1b。2026-10-14）。
/// **`Finished` にして池の番号を返す。** 印（`process_exited` と終了ステータス）はスロットの表に在り、主スレッドが次の
/// システムコールの入口か戻りで見て出る。**BKL の内側で呼ぶ**（システムコールの入口）。切り替えて戻らないのは呼び手が
/// [`park_finished_thread_task`] で行う。
///
/// `ended_it` が真なら、この呼び出し（`exit_group`・`tkill`・`futex` の行き詰まり）が印を立てた側である——**同じスロットの
/// 待っているタスクを全部起こす**（[`wake_waiting_tasks_of_slot`]）。偽なら、印は別のスレッドが立てていて、このスレッドは
/// システムコールの入口か戻りでそれを見ただけである（起こされた側か、印の後に入った側）。起こすのは立てた側だけでよい。
pub fn mark_current_thread_finished_after_process_exit(
    number: u64,
    status: u64,
    ended_it: bool,
) -> usize {
    let index = current_thread_index().expect("only a thread task ends the process this way");
    let task = THREAD_TASK_FIRST + index;
    debug_assert!(crate::bkl::held_by_this_cpu());
    scheduler::set_state(task, TaskState::Finished);
    if ended_it {
        wake_waiting_tasks_of_slot(current_ring3_slot());
        serial_line(format_args!(
            "thread: tid {} (task {task}) ended the process through system call {number} with status {status}; the \
             process ends at the main thread's next system call or tick",
            thread_tid(index)
        ));
    } else {
        serial_line(format_args!(
            "thread: tid {} (task {task}) found the process ended at system call {number}; it is finished",
            thread_tid(index)
        ));
    }
    index
}

/// 池のスレッドのタスクが、プロセスを終わらせる印の立った後に Ring 3 で回っていて、ティックに割り込まれた（M3a。2026-10-17。
/// ZEIKOS-242。`crate::interrupts` の `process_end_at_tick`）。**`Finished` にする。** 切り替えは呼び手（ティックの経路の
/// `on_timer_tick`）が行い、`Finished` なので二度と選ばれない。
///
/// # 割り込みの中から終える
///
/// **ティックの入口は BKL を取ってある**（呼び手の中）。**捨てる枠は無い**——入口の関数はふつうに戻り、入口のスタブが次の
/// タスクの文脈へ切り替える。このタスクの文脈（`IrqContext`）は、保存したスタックポインタの先に残るだけである。
/// **カーネルのスタックは空けない**——池の番号ごとに固定のスタックで、刈り取り（[`reap_thread_task`]）は走っていない側が、
/// 次の `clone` かプロセスの終わりに行う。
pub fn finish_thread_task_at_tick() {
    let index = current_thread_index().expect("only a thread task is finished at a tick");
    let task = THREAD_TASK_FIRST + index;
    debug_assert!(crate::bkl::held_by_this_cpu());
    scheduler::set_state(task, TaskState::Finished);
    THREADS_FINISHED_AT_TICK.fetch_add(1, Ordering::Relaxed);
    serial_line(format_args!(
        "thread: tid {} (task {task}) was in ring 3 at a tick after the process ended; it is finished",
        thread_tid(index)
    ));
}

/// [`finish_thread_task_at_tick`] が終えた池のスレッドの本数の累計（2026-10-18。ZEIKOS-242）。起動時の確かめが、
/// `m3a-exit-group-thread-spins-rust` の前後の差で、この道を通ったことを見る。
static THREADS_FINISHED_AT_TICK: AtomicU64 = AtomicU64::new(0);

/// `THREADS_FINISHED_AT_TICK` の値。
pub fn threads_finished_at_tick() -> u64 {
    THREADS_FINISHED_AT_TICK.load(Ordering::Relaxed)
}

/// 主スレッドが、プロセスを終わらせる印の立った後に Ring 3 で回っていて、ティックに割り込まれた（M3a。2026-10-17。ZEIKOS-242）。
/// 行を出すだけである——遠征を出るのは、呼び手が返す出口の動き（`EndExcursion`）で入口が行う。**行に数を入れない**
/// （何回目のティックかは、ティックの位置で変わる）。
pub fn note_main_thread_ended_at_tick(slot: usize) {
    serial_line(format_args!(
        "process: the main thread in ring3 slot {slot} was in ring 3 at a tick after another thread ended the process; \
         it leaves ring 3 here instead of at its next system call"
    ));
}

/// `Finished` にした池のタスクが、切り替えて二度と戻らない（スレッドの `exit` の出口。M3a）。
///
/// # 捨てるカーネルスタックの枠に、`Drop` の要るものを残さない
///
/// **ここから先、このタスクは選ばれないので、呼び手の枠に積まれたものは `Drop` されない。** 呼び手（`crate::syscall` の
/// スレッドの `exit`）は、BKL のガードを解き（`bkl.take()`）、ロックのガード・`Box`・`Vec` を持たない形でここへ来る。
/// **`debug_assert!` で、BKL を持っていないこと（[`crate::bkl::held_by_this_cpu`]）と、`InterruptGuard`／`Locked` を
/// 持っていないこと（`critical_nesting_depth` が 0）を確かめる**——型で表せる 2 つはこれで、`Box`・`Vec` は doc で守る
/// （どちらもカーネルのヒープのもので、システムコールの入口の経路には無い）。
///
/// # 切り替えの形
///
/// `yield_now`（`int` で切り替えの経路へ入る）。**IF=0 のまま呼べる**（ソフトウェア割り込み。`sys_read` の待ちと同じ）。
/// `Finished` なので `pick_next` は選ばず、`loop` は 1 周目で切り替えたきりである。
pub fn park_finished_thread_task() -> ! {
    debug_assert!(!crate::bkl::held_by_this_cpu());
    debug_assert_eq!(critical_nesting_depth(), 0);
    debug_assert_eq!(scheduler::state(current_index()), TaskState::Finished);
    loop {
        yield_now();
    }
}

/// 池の `index` 本目のタスクを刈り取る（`Finished` → `Uninitialized`。`ADR-0085` の決定 3）。**刈り取ったら tid と
/// カーネルスタックの高水位。** `Finished` でなければ何もしない。
///
/// **刈り取るのは、走っていない側である**——`clone` の入口（遅延の刈り取り）か、プロセスの終わり
/// （[`finish_threads_of_slot`]）。そのタスクの `exit` の経路の枠まで積まれた後なので、高水位は最大の値である。
/// 世代を進め、欄を登録のとおりに戻し、`CLONE_CHILD_CLEARTID` のアドレスを 0 にする。
///
/// **半分の線を越えていたら止まる**（足した 1 本と同じ線。`ring3_task_main`）。
pub fn reap_thread_task(index: usize) -> Option<(u64, usize)> {
    let task = THREAD_TASK_FIRST + index;
    if scheduler::state(task) != TaskState::Finished {
        return None;
    }
    debug_assert_ne!(
        current_index_if_any(),
        Some(task),
        "a thread task does not reap itself"
    );
    let tid = thread_tid(index);
    let used = thread_task_stack_high_water(index);
    let generation = THREAD_GENERATIONS[index].fetch_add(1, Ordering::Relaxed) + 1;
    set_thread_tid_address(index, 0);
    {
        // **欄を登録のとおりに戻す**（[`registered_thread_task`]。担当は登録のまま BSP で、起こすときに親と突き合わせる）。
        let registered = registered_thread_task(index);
        debug_assert_eq!(
            registered.owner,
            scheduler::owners()[task],
            "the owner never changes"
        );
        let _no_switch = common::critical::InterruptGuard::enter();
        scheduler::init_task(task, registered);
    }
    THREADS_REAPED.fetch_add(1, Ordering::Relaxed);
    let over_half = used * 2 > RING3_TASK_STACK_SIZE;
    serial_line(format_args!(
        "thread: task {task} (tid {tid}) reaped; it used {used} of {RING3_TASK_STACK_SIZE} byte(s) of its kernel \
         stack ({}%), over half={over_half} (expected false); the pool index {index} moves to generation \
         {generation}; the page below the stack is a guard page",
        used * 100 / RING3_TASK_STACK_SIZE
    ));
    if over_half {
        serial_line(format_args!(
            "[ERROR] thread: task {task} used more than half of its kernel stack ({used} of \
             {RING3_TASK_STACK_SIZE}); decide the size again with a measurement; halting"
        ));
        common::arch::x86_64::halt_forever();
    }
    Some((tid, used))
}

/// 池の `index` 本目のカーネルスタックの高水位。**底から目印でない最初の位置を探す**（`ring3_task_stack_high_water` と
/// 同じ）。
fn thread_task_stack_high_water(index: usize) -> usize {
    let (guard, _) = thread_task_stack_bounds(index);
    let bottom = (guard.as_u64() + GUARD_SIZE as u64) as *const u8;
    for offset in 0..RING3_TASK_STACK_SIZE {
        // SAFETY: `offset` はスタック本体の中である。読み取りのみ。
        if unsafe { bottom.add(offset).read_volatile() } != crate::arch::x86_64::KERNEL_STACK_FILL {
            return RING3_TASK_STACK_SIZE - offset;
        }
    }
    0
}

/// スロット `slot` のプロセスの、生きている池のタスクを全部終えて刈り取る（プロセスの終わり。`ADR-0085` の決定 3）。
/// **返すのは (終えた本数, そのうちカーネルの中で止まっていた本数)。** 終えたのは `Finished` でなかったもので、自分で
/// `exit` して `Finished` のまま残っていたものは、数えずに刈り取るだけである（`exit` の行が既に出ている）。
///
/// # 止める処理は要らない
///
/// 全部のユーザーのタスクが BSP 担当で（決定 5・7）、走っているのは呼び手（主スレッド）だけなので、残りは `Ready` か
/// `Waiting` のまま止まっている。欄を `Finished` にすれば二度と選ばれず、`Waiting` の理由は欄ごと消える（起こす側は
/// `Waiting` でない欄に何もしない。**待ちの登録は `Task` の欄の中にしか無い**——パイプ・ソケット・キーボード・タイマの
/// 起こす側は欄を走査するだけで、待つタスクの番号を別に控えない。前景の持ち主はスロットと深さで、タスクではない）。
/// **捨てるスタックの上の文脈は、戻らない。**
///
/// # カーネルの中で止まっているスレッドの枠を捨てても安全な理由（2026-10-14）
///
/// 止まっているスレッドは、Ring 3 で止まっている（枠はカーネルの入口の文脈だけ）か、システムコールの中の `yield_now`
/// で止まっている。**スレッドから届く `yield_now` の呼び手は次の全部で、どれも譲る前に BKL のガードを `bkl.take()` で解き、
/// 枠に残るのは整数・固定長の配列・`Copy` の証明トークンだけである**（`Box`・`Vec`・`Arc`・`Rc` は `crate::syscall`・
/// `crate::task`・`crate::pipe`・`crate::socket`・`crate::process_state` に 1 つも無く、アロケータの貸し出し `Loan` は
/// 取れたときにだけ生まれて譲る前に返している）。
///
/// - `sched_yield`（`dispatch`）、`read`・`write` のパイプとソケットの待ち（`read_from_pipe`・`write_to_pipe`・
///   `read_from_socket`・`write_to_socket`・`wait_until_readable`）、`accept` の待ち、`poll` の待ち、キーボードの待ち
///   （`wait_for_keyboard`）、`nanosleep`・`clock_nanosleep` と `borrow_allocator` の待ち（`sleep_until_ticks`。
///   貸し出しは取れるまで持たない）、子の待ち（`wait_child_from_ring3` → `userland::wait_for_ring3_task`。
///   `InterruptGuard` は譲る前に落とす）。
/// - `spawn` の 3 つの形はスレッドからは断るので、その中の `yield_now` には届かない。`run_excursion` の入れ子も同じ。
///
/// **機械でも守る**——`InterruptGuard`／`Locked` を持ったままの譲りは `on_yield` の深さの検査が止め、**池のタスクが BKL を
/// 持ったまま譲る形は `yield_now` が割り込みを起こす前に名指しして止める**（`report_thread_yield_with_bkl`）。この 2 つが、捨てる枠に `Drop` の
/// 要るガードが残っていないことの根拠である。
///
/// **呼ぶのは、空間を壊す前、BKL の内側である**（`crate::userland`。`forget_task_root_before_destroy` より前——刈り取りが
/// `page_table_root` を 0 へ戻すので、あちらは何も見つけない）。主スレッドの `exit` に生きているスレッドが残っていた
/// ときも、M3a ではこの形で終える（待つ形は、プロセスの終わり方の課題で。`docs/deferred-decisions.md`）。
/// **「全部 BSP」に依っている**——`Finished` にしてから刈り取るまでの間に、別の CPU がそのタスクを走らせることも
/// 刈り取ることも無い（`ADR-0085` の一覧）。
pub fn finish_threads_of_slot(slot: usize) -> (usize, usize) {
    debug_assert!(crate::bkl::held_by_this_cpu());
    let mut ended = 0;
    let mut parked_in_kernel = 0;
    for index in 0..THREAD_TASKS {
        let task = THREAD_TASK_FIRST + index;
        if scheduler::state(task) == TaskState::Uninitialized || scheduler::ring3_slot(task) != slot
        {
            continue;
        }
        debug_assert_ne!(
            current_index_if_any(),
            Some(task),
            "the main thread ends the process, not a thread"
        );
        if scheduler::state(task) != TaskState::Finished {
            scheduler::set_state(task, TaskState::Finished);
            ended += 1;
            if !crate::arch::x86_64::thread_task_in_ring3(index) {
                parked_in_kernel += 1;
            }
        }
        reap_thread_task(index);
    }
    (ended, parked_in_kernel)
}

/// 池が尽きて `clone` を断った回数（計測）。
pub fn pool_exhausted_refusals() -> u64 {
    POOL_EXHAUSTED_REFUSALS.load(Ordering::Relaxed)
}

/// 刈り取った池のタスクの延べ本数（計測）。
pub fn threads_reaped() -> u64 {
    THREADS_REAPED.load(Ordering::Relaxed)
}

/// 池のタスクの担当が、親の担当か今の CPU と違った（`ADR-0085` の決定 5）。**止める。**
#[inline(never)]
#[cold]
fn report_thread_owner_mismatch(
    task: usize,
    owner: usize,
    parent: usize,
    parent_owner: usize,
    cpu: usize,
) -> ! {
    serial_line(format_args!(
        "[ERROR] thread: task {task} is owned by cpu {owner}, but its parent task {parent} is owned by cpu \
         {parent_owner} and clone runs on cpu {cpu}; a thread must stay on its creator's cpu (ADR-0085, decision 5); \
         halting"
    ));
    common::arch::x86_64::halt_forever();
}

/// tid が `pid_t` に収まらなくなった（`ADR-0085` の決定 8）。**止める。**
#[inline(never)]
#[cold]
fn report_thread_tid_overflow(index: usize, generation: u64, tid: u64) -> ! {
    serial_line(format_args!(
        "[ERROR] thread: the tid for pool index {index} at generation {generation} would be {tid}, beyond pid_t; \
         halting"
    ));
    common::arch::x86_64::halt_forever();
}

/// 切り替えで入るタスクの `kernel_entry_stack_top` の欄が 0 だった（W1-c-3c）。**止める。**
///
/// **別の関数にしてある理由**——**`schedule_switch` のフレームを広げないため**
/// （[`swap_page_table_root_for_switch`] と同じ形）。
#[inline(never)]
#[cold]
fn report_zero_kernel_entry_stack_top_on_switch(next: usize) -> ! {
    serial_line(format_args!(
        "[ERROR] task: task {next} has RSP0 0 in its field; switching to it would load 0 into \
         TSS.RSP0 and the readback would compare 0 with 0 (W1-c-3c); halting"
    ));
    common::arch::x86_64::halt_forever();
}

/// 載った回復点が、入るタスクのスロットの行の外だった（W1-c-4）。**止める。**
///
/// **別の関数にしてある理由**——**`schedule_switch` のフレームを広げないため**（`format_args!` の一時値）。
#[inline(never)]
#[cold]
fn report_foreign_recovery_on_switch(next: usize, recovery: u64) -> ! {
    serial_line(format_args!(
        "[ERROR] task: switching to task {next} while the recovery point is {recovery:#x}, which \
         is outside the rows of {:?}; folding that task would jump to another task's recovery \
         point; halting",
        excursion_home_of(next)
    ));
    common::arch::x86_64::halt_forever();
}

/// 切り替えで入るタスクの保存 RSP が、どのスタックに在るはずか（W1-c-3b）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExpectedStack {
    /// そのタスク自身のカーネルスタック。
    Kernel,
    /// そのタスクのスロットの、添字 `index` の遠征スタック。
    Excursion { index: usize },
}

/// 深さの欄（入っている遠征の数）から、期待するスタックを引く（W1-c-3b）。
///
/// **0 は遠征に入っていない。** **`n` 個入っているなら、いちばん内側の遠征のカーネル入場は
/// 添字 `n - 1` の遠征スタックに載る**（`ring3::run_excursion` は深さ `d` の遠征の RSP0 を
/// 添字 `d` のスタックの上端へ据え、その後で数を `d + 1` にする）。
const fn expected_stack(depth_count: usize) -> ExpectedStack {
    if depth_count == 0 {
        ExpectedStack::Kernel
    } else {
        ExpectedStack::Excursion {
            index: depth_count - 1,
        }
    }
}

/// 今のタスクが使う Ring 3 のスロット（W1-c-3）。
///
/// **まだ誰も走らせていなければ 0 である**——**起動の途中、タスクが 1 本も割り当てられていない
/// 時点で Ring 3 の遠征が走る**（`current_index_if_any` の doc）。**それはメインのタスクになる
/// 起動の直線上なので、スロット 0 が正しい。**
///
/// **既定の起動では必ず 0 である**——**`RING3_TASK` は `concurrent-test` の構成でだけ走る**（W1-c-4）。
#[inline(always)]
pub fn current_ring3_slot() -> usize {
    match current_index_if_any() {
        Some(task) => scheduler::ring3_slot(task),
        None => 0,
    }
}

/// 今のタスクの、遠征の状態と回復点の置き場（M3a。2026-10-13。`ExcursionHome` の doc）。
///
/// **まだ誰も走らせていなければスロット 0 である**（[`current_ring3_slot`] と同じ理由）。**池のタスクは自分の番号、ほかは
/// スロットである**（[`excursion_home_of`]）。`#[inline(never)]` は `ring3::current_excursion_slot` と同じ理由（呼ぶ箇所の
/// フレームに一時値を置かない）。
#[inline(never)]
pub fn current_excursion_home() -> crate::arch::x86_64::ExcursionHome {
    match current_index_if_any() {
        Some(task) => excursion_home_of(task),
        None => crate::arch::x86_64::ExcursionHome::Slot(0),
    }
}

/// タスクの、遠征の状態と回復点の置き場（M3a）。**池のタスクは `Thread(池の番号)`、ほかは `Slot(欄のスロット)`。**
/// **切り替えが、入る側のタスクのもので検算する**（`schedule_switch`）。
pub fn excursion_home_of(task: usize) -> crate::arch::x86_64::ExcursionHome {
    if is_thread_task(task) {
        crate::arch::x86_64::ExcursionHome::Thread(task - THREAD_TASK_FIRST)
    } else {
        crate::arch::x86_64::ExcursionHome::Slot(scheduler::ring3_slot(task))
    }
}

/// 今のタスクの `RSP0` の欄を据える（W1-b。遠征の出入りが呼ぶ）。
///
/// **`ring3::run_excursion` が `gdt::set_active_kernel_entry_stack_top` を呼ぶのと対である**——**あちらは
/// TSS を書き、こちらは「次にこのタスクへ戻るとき、何を書くか」を残す。**
/// **切り替えはこの欄を読む**（`schedule_switch`）。
pub fn note_current_kernel_entry_stack_top(top: u64) {
    let Some(index) = current_index_if_any() else {
        return;
    };
    scheduler::set_kernel_entry_stack_top(index, top);
}

/// 今のタスクの CR3 の欄を据える（W1-b-2。遠征の出入りが呼ぶ）。
///
/// **W1-c-2 で `pub` を外した。** **呼ぶのは [`switch_page_table_root_and_note`] だけである**
/// ——**載せ替えと控えを割り込みを止めて一続きにする経路を、1 つに絞るため。**
fn note_current_page_table_root(value: u64) {
    let Some(index) = current_index_if_any() else {
        return;
    };
    scheduler::set_page_table_root(index, value);
}

/// 本番のカーネルの PML4（W1-c-2）。**タスクの `page_table_root` の欄が 0 のとき、切り替えが載せる値である。**
///
/// **0 は「まだ控えていない」である。** **控える前に切り替えが起きたら、切り替えが止める**
/// （[`swap_page_table_root_for_switch`]）——**何を載せればよいか分からないまま進めない。**
static KERNEL_PAGE_TABLE_ROOT: AtomicU64 = AtomicU64::new(0);

/// 本番のカーネルの PML4 を控える（W1-c-2）。**起動の直線上から 1 回だけ呼ぶ。**
///
/// **呼ぶ位置は恒等を外した直後である**（`kernel_main`）。**恒等の除去は同じ表を載せ直すだけで、
/// その後に本番のページテーブルは変わらない。** **最初の切り替え（協調デモ）より前である。**
///
/// **判定行は出さない。** **同じ値は起動ログの `identity-removal: begin. live PML4=` が出している**
/// ——**行を足すと、この段階の「アドレスだけ」が崩れる。**
pub fn record_kernel_page_table_root() {
    KERNEL_PAGE_TABLE_ROOT.store(
        crate::arch::x86_64::active_page_table_root().as_u64(),
        Ordering::SeqCst,
    );
}

/// 欄の値から、載せる CR3 を引く（W1-c-2）。
///
/// **0 は「ユーザー空間を載せていない」なので、カーネルの表である**（`Task::page_table_root` の doc）。
const fn page_table_root_to_load(field: u64, kernel_root: u64) -> u64 {
    if field == 0 {
        kernel_root
    } else {
        field
    }
}

/// CR3 を載せ、今のタスクの欄へ控える（W1-c-2）。**この 2 つを、割り込みを止めて一続きにする。**
///
/// # なぜ一続きでなければならないか
///
/// **載せてから控えるまでの間に切り替えが入ると、切り替えの検算が「欄と実物が違う」を見て止まる。**
/// **止めなければ、戻ってくるときに古い値を載せる。**
/// **深さ 0 の `init` は IF=1 のまま、BKL を持たずにここを通る**
/// （`userland::run_loaded_program`。**BKL を取るのは空間を破棄する区間だけである**）。
///
/// # 別の関数にしてある理由
///
/// **`run_loaded_program` のフレームを広げないため**——**あのフレームは `spawn` の子が走っている間ずっと
/// 深さ 0 の遠征スタックに載る**（W1-b-2 の実測。`docs/coding-standards.md`）。
///
/// # Safety
///
/// [`crate::arch::x86_64::set_active_page_table_root`] と同じ契約。**`noted` は、載せた後にこのタスクが
/// 載せていることになる値である**（0 ならカーネルの表）。
#[inline(never)]
pub unsafe fn switch_page_table_root_and_note(load: common::addr::PhysAddr, noted: u64) {
    let _no_switch = common::critical::InterruptGuard::enter();
    // SAFETY: 呼び出し元契約。
    unsafe { crate::arch::x86_64::set_active_page_table_root(load) };
    note_current_page_table_root(noted);
}

/// 切り替えで CR3 を入れ替える（W1-c-2）。**出る側を検算し、入る側を載せる。**
///
/// # 出る側の検算
///
/// **出るタスクの欄（0 ならカーネルの表）が、いま載っている CR3 と一致すること。**
/// **一致しないのは、欄へ控えずに CR3 を変えた経路が在るということである**——**そのまま切り替えると、
/// 戻ってくるときに違う表を載せる。** **静かに効く側なので止める。**
///
/// # 既定の起動では必ず一致し、載せ替えも起きない
///
/// **遠征中に切り替えが起きないので、切り替えるタスクの欄はどれも 0 である。** **違う値になるのは W1-c-4 からである。**
/// **W1-c-4 の `concurrent-test` では実際に載せ替える**（実測で 82 回。`PAGE_TABLE_ROOT_LOADS_ON_SWITCH`）。
/// **それでも検算を設けるのは、「起きない見込み」を観測に変えるためである**——**起動時の空間の演習に
/// 切り替えが割り込む形が在れば、ここで止まる。**
///
/// # 別の関数にしてある理由
///
/// **`schedule_switch` のフレームを広げないため**（`format_args!` の一時値。`report_double_selection` と同じ形）。
#[inline(never)]
fn swap_page_table_root_for_switch(current: usize, next: usize) {
    let kernel_root = KERNEL_PAGE_TABLE_ROOT.load(Ordering::SeqCst);
    let live_root = crate::arch::x86_64::active_page_table_root().as_u64();
    let outgoing_root = page_table_root_to_load(scheduler::page_table_root(current), kernel_root);
    if kernel_root == 0 || live_root != outgoing_root {
        serial_line(format_args!(
            "[ERROR] task: task {current} is leaving with CR3 {live_root:#x} but its field expects \
             {outgoing_root:#x} (kernel CR3 {kernel_root:#x}, 0 means it was never recorded); a CR3 \
             change was not recorded in the task, so switching back would load the wrong table; \
             halting"
        ));
        common::arch::x86_64::halt_forever();
    }
    let incoming_root = page_table_root_to_load(scheduler::page_table_root(next), kernel_root);
    if incoming_root == live_root {
        return;
    }
    let Some(table) = common::addr::PhysAddr::new(incoming_root) else {
        serial_line(format_args!(
            "[ERROR] task: task {next} carries CR3 {incoming_root:#x}, which is not a physical \
             address; halting"
        ));
        common::arch::x86_64::halt_forever();
    };
    // 破壊テスト (W1-c-4, task-switch-no-cr3): 載せない。**入ったタスクが出る側の空間で走り、次に出るときの
    // 検算（上）が「欄と実物が違う」を見て止まる。**
    #[cfg(not(feature = "task-switch-no-cr3"))]
    {
        PAGE_TABLE_ROOT_LOADS_ON_SWITCH.fetch_add(1, Ordering::Relaxed);
        // SAFETY: 入る側の値は、欄が 0 ならカーネルの表、0 以外ならその空間の持ち主が生きている間だけ
        // 持つ値である（`Task::page_table_root` の不変条件）。どちらもカーネルの上位を共有するので、切り替えても
        // 実行中のコードと、いま乗っているカーネルスタックは見え続ける。呼ぶのは `schedule_switch`
        // だけで、IF=0 かつ BKL の内側である。
        unsafe { crate::arch::x86_64::set_active_page_table_root(table) };
    }
    #[cfg(feature = "task-switch-no-cr3")]
    let _ = table;
}

/// 破棄する空間を指したままのタスクがあれば、その欄を 0 へ戻す（W1-b-2）。
///
/// **戻したら `true` を返す。** **それは不変条件が破れかけていたことを意味する**
/// ——**遠征の戻りが元の値へ戻していれば、ここは何も見つけない。**
/// **呼ぶ側はそれを `ERROR` として報せる**（黙って直さない）。
///
/// **全タスクを見る。** **いまユーザー空間を載せるのは 1 本だけだが、
/// W1-c で 2 本になっても同じ形で効く。**
pub fn forget_page_table_root_if(root: u64) -> bool {
    let mut forgot = false;
    for index in 0..TASK_COUNT {
        if scheduler::page_table_root(index) == root {
            scheduler::set_page_table_root(index, 0);
            forgot = true;
        }
    }
    forgot
}

/// 今のタスクの遠征の深さの欄を据える（W1-b。遠征の出入りが呼ぶ）。
pub fn note_current_excursion_depth(depth: usize) {
    let Some(index) = current_index_if_any() else {
        return;
    };
    scheduler::set_excursion_depth(index, depth);
}

/// 今のタスクを待たせる（W2-b。`ADR-0061`）。**呼ぶ者は W2-c で足す。**
///
/// # 眠るのは呼び出し側である
///
/// **ここは欄を変えるだけで、`hlt` もしなければ切り替えもしない。** **呼び出し側が、
/// 欄を変えてから `yield_now` で譲る**——**そこで `pick_next` がこのタスクを飛ばし、
/// 実行可能な者が居なければ BSP 用アイドルへ落ちる**（W2-c で落ち先を変える）。
///
/// # 割り込みを止めた文脈から呼ぶこと
///
/// **欄を変えてから譲るまでの間に合図が来ると、起こす側が「待っている者」を見つけられず、
/// 誰も起こさないまま眠る。** **W2-c-2 で確かめた**——**呼ぶのは `sys_read` で、システムコールの入口は
/// どちらも IF=0 で入る**（`int 0x80` は割り込みゲートが、`syscall` 命令は SFMASK が IF を落とす。
/// `crate::arch::x86_64::system_call_entry`）。**BKL を解いても IF は戻らない**
/// （`EntryInterruptGuard` は保存した RFLAGS が IF=1 のときだけ戻す。実測）——**だから
/// ウィンドウは構造で閉じている。**
// 破壊テスト `read-never-waits` では待たないので、呼ぶ者が居なくなる。
#[cfg_attr(feature = "read-never-waits", allow(dead_code))]
pub(crate) fn set_current_waiting(on: Wait) {
    set_current_waiting_set(WaitSet::single(on));
}

/// 今のタスクを、理由の集合で待たせる（`ADR-0066` の Y-b）。**呼ぶのは `poll` である。**
///
/// **1 理由の入口（[`set_current_waiting`]）はこれを 1 本の集合で呼ぶ**——**欄を据える場所を
/// 2 つに分けない。**
///
/// # 眠るのは呼び出し側である。割り込みを止めた文脈から呼ぶこと
///
/// **[`set_current_waiting`] の doc と同じである。** ここに複製しない。
pub(crate) fn set_current_waiting_set(set: WaitSet) {
    let Some(index) = current_index_if_any() else {
        return;
    };
    // **集合に入った本数の最大を数える（Y-b の計測）。** **大きさを実測で決めるためである**
    // （[`MAX_WAIT_REASONS`] の doc）。**判定も読む**（`poll` の検査の判定「集合に 2 本入った」）。
    MAX_WAIT_SET_LEN.fetch_max(set.len() as u64, Ordering::Relaxed);
    // **2 本が同時に待つ形を数える（`ADR-0063` の (b3) の計測）。** **他のタスクが既に
    // 待っていれば 1 つ足す。** **`sleep 0.2 | cat` で初めて出る**——**持ち越しの行
    // 「作っても出ない」が偽になる観測である**（`docs/deferred-decisions.md`）。
    let another_is_waiting = (0..TASK_COUNT)
        .filter(|other| *other != index)
        .any(|other| matches!(scheduler::state(other), TaskState::Waiting(_)));
    if another_is_waiting {
        WAITING_TOGETHER.fetch_add(1, Ordering::Relaxed);
    }
    scheduler::set_state(index, TaskState::Waiting(set));
}

/// 待ちの集合に入った理由の最大本数（`ADR-0066` の Y-b の計測）。
static MAX_WAIT_SET_LEN: AtomicU64 = AtomicU64::new(0);

/// 待ちの集合に入った理由の最大本数（`ADR-0066` の Y-b）。**`init` が検査の完了時に出す。**
pub fn max_wait_set_len() -> u64 {
    MAX_WAIT_SET_LEN.load(Ordering::Relaxed)
}

/// 待ちの欄を据えたとき、他のタスクも既に待っていた回数（`ADR-0063` の (b3) の計測）。
static WAITING_TOGETHER: AtomicU64 = AtomicU64::new(0);

/// `WAITING_TOGETHER` の値。**`init` がセッションの後に出す。**
pub fn waiting_together() -> u64 {
    WAITING_TOGETHER.load(Ordering::Relaxed)
}

/// その合図を待っているタスクを起こす（W2-b。`ADR-0061`）。**起こした本数を返す。**
///
/// # 合図で引く
///
/// **[`TaskState::Waiting`] の中身と突き合わせる**——**だから [`TaskState::Blocked`] と
/// 分けてある**（あちらは理由が欄の外に在るので、キー入力で起こしてよいかが判らない）。
///
/// # 空振りで起こしてよい
///
/// **起こされた側は、読めなければまた待つ**（`ADR-0061`）。**離鍵のように、積まれても
/// 読み手のバイトにならない合図が在るためである。**
/// **呼ぶのは IRQ1 のハンドラである**（W2-c-2）。**IF=0 かつ BKL の内側で、切り替えが
/// 状態を書くのと同じ文脈である。**
// 破壊テスト `keyboard-does-not-wake` では呼ぶ者が居なくなる。
#[cfg_attr(feature = "keyboard-does-not-wake", allow(dead_code))]
pub(crate) fn wake_tasks_waiting_on(on: Wait) -> usize {
    let mut woken = 0;
    for index in 0..TASK_COUNT {
        let state = scheduler::state(index);
        // **合図で引く。**
        //
        // 破壊テスト (W2-d+, wake-ignores-the-reason): 合図を見ずに、待っている者を全部起こす。
        // **W2-c-2 では用意できなかった**——**合図が 1 つしか無かったので、見なくても結果が
        // 同じだった**（緑を出す道の「変化が無い」）。**タイマの待ちが入ったので、打鍵が
        // 眠っている者を起こす形で初めて効く。**
        #[cfg(not(feature = "wake-ignores-the-reason"))]
        let matches = waits_on(state, on);
        #[cfg(feature = "wake-ignores-the-reason")]
        let matches = matches!(state, TaskState::Waiting(_));
        if matches {
            // **起こす前に、理由が合っていたかを別に確かめる（W2-d+ の関係の検出器）。**
            // **上の選び方とは独立に、欄の中身と合図を突き合わせる**——**選び方が壊れると
            // ここが数える。** **本番では構造で 0 である。**
            //
            // **Y-b で言い換えた**——**「合図と違う理由で待っていた」から「`on ∉ S` の者を
            // 起こした」へ**（`ADR-0066` の Q3）。**構造で 0 である理由も同じ**——**所属判定が
            // 起こす条件そのものだからである。**
            if !waits_on(state, on) {
                WOKEN_FOR_ANOTHER_REASON.fetch_add(1, Ordering::Relaxed);
            }
            scheduler::set_state(index, TaskState::Ready);
            woken += 1;
        }
    }
    if woken > 0 {
        WAKES_ISSUED.fetch_add(woken as u64, Ordering::Relaxed);
    }
    woken
}

/// その合図を待っているタスクが居るか（W2-c-2 の関係の検出器）。
///
/// **起こす側が「積んだが起こさなかった」を数えるために要る**——**積んだ時点で待っている者が
/// 居たかどうかは、積む側にしか分からない。**
pub(crate) fn someone_waits_on(on: Wait) -> bool {
    (0..TASK_COUNT).any(|index| waits_on(scheduler::state(index), on))
}

/// その合図を待っているタスクを、多くても `limit` 本起こす（`FUTEX_WAKE` の `val`。`ADR-0081` の Addendum。2026-10-14）。
/// **起こした本数を返す。** 合図で引く形は [`wake_tasks_waiting_on`] と同じで、本数の上限だけが違う。
///
/// **呼ぶのはシステムコールの入口（BKL の内側。IF=0）である。**
pub(crate) fn wake_up_to_tasks_waiting_on(on: Wait, limit: usize) -> usize {
    let mut woken = 0;
    for index in 0..TASK_COUNT {
        if woken >= limit {
            break;
        }
        if waits_on(scheduler::state(index), on) {
            scheduler::set_state(index, TaskState::Ready);
            woken += 1;
        }
    }
    if woken > 0 {
        WAKES_ISSUED.fetch_add(woken as u64, Ordering::Relaxed);
    }
    woken
}

/// そのスロット（プロセス）の待っているタスクを、理由を問わず全部起こす（M3a の 3-1b。2026-10-14。2026-10-20 に futex の
/// 待ちだけから広げた。`ADR-0085` の Addendum）。**起こした本数を返す。** 空振りの起こしである（`ADR-0061`）——起きた側は、
/// 待ちの所（`crate::syscall` の `sleep_released`）で終わりの印を見て `-EINTR` で戻り、システムコールの出口で出る。
///
/// **呼ぶのは、スレッドがプロセスを終わらせる印を立てた所である**（`finish_thread_task_on_fault` と、`exit_group`・`tkill`・
/// `futex` の行き詰まりの出口）。主スレッドがパイプ・epoll・`join` の futex などで眠っている間にスレッドがプロセスを終わらせると、
/// 起こす者が居ない——印はシステムコールの出口で見るので、眠ったままでは永久に終わらない。
///
/// **起こすのは、そのスロットの `Waiting` のタスクだけである**（`roused_by_process_end`）。ほかのスロット（切り離して起動した
/// 1 本など）は起こさない。子の待ち（`Wait::Child`）も起きて印を見る（2026-12-13 から。`crate::syscall` の
/// `wait_child_from_ring3`。以前は印を見ずに待ち直し、Ctrl+C で起こされても眠り続けていた）。
///
/// **BKL の内側（IF=0）で呼ぶ。**
pub fn wake_waiting_tasks_of_slot(slot: usize) -> usize {
    debug_assert!(crate::bkl::held_by_this_cpu());
    // 破壊テスト (M3a の 3-2, process-end-keeps-futex-sleepers-test): 起こさない。`join` で眠る主スレッドが永久に残り、
    // `m3a-exit-group-join-rust` で起動が止まる（3-1b で 1 回確かめた形を、検査の項目にした）。
    if cfg!(feature = "process-end-keeps-futex-sleepers-test") {
        return 0;
    }
    let mut woken = 0;
    // 起こした本数は、起動ログの `futex:` の行（futex の待ちだけ。プロセスごと）と、種類ごとの累計（[`process_end_counts`]）に入る。
    // **`thread:` の行には出さない**——ティックでスレッドが先に走ると主スレッドはまだ眠っておらず 0 になり、行が揺れる（実測）。
    for index in 0..TASK_COUNT {
        let Some(set) =
            roused_by_process_end(scheduler::state(index), scheduler::ring3_slot(index), slot)
        else {
            continue;
        };
        // 破壊テスト (2026-10-20, process-end-wakes-only-futex-test): futex の待ちだけを起こす（2026-10-19 までの形）。確かめの
        // イメージ（wl-exit-group-waits-rust）の主スレッドがパイプで眠ったまま残り、起動が止まる。
        if cfg!(feature = "process-end-wakes-only-futex-test")
            && !set.waits_on_a_futex_of_slot(slot as u8)
        {
            continue;
        }
        scheduler::set_state(index, TaskState::Ready);
        woken += 1;
        if let Some(kind) = set.kind() {
            PROCESS_END_ROUSED[kind as usize].fetch_add(1, Ordering::Relaxed);
        }
        if set.waits_on_a_futex_of_slot(slot as u8) {
            PROCESS_END_WAKES.fetch_add(1, Ordering::Relaxed);
        }
    }
    if woken > 0 {
        WAKES_ISSUED.fetch_add(woken as u64, Ordering::Relaxed);
    }
    woken
}

/// プロセスの終わりの印で起こすタスクか（純粋な論理。2026-10-20）。**そのスロットの `Waiting` のタスクなら、その待ちの集合を
/// 返す。** `Ready`・`Finished` などと、ほかのスロットのタスクは `None`。
fn roused_by_process_end(state: TaskState, task_slot: usize, slot: usize) -> Option<WaitSet> {
    match state {
        TaskState::Waiting(set) if task_slot == slot => Some(set),
        _ => None,
    }
}

/// プロセスの終わりの印が起こした futex の待ちの本数の累計（[`wake_waiting_tasks_of_slot`]。計測）。
static PROCESS_END_WAKES: AtomicU64 = AtomicU64::new(0);

/// プロセスの終わりの印が起こした待ちの本数の累計、種類ごと（[`wake_waiting_tasks_of_slot`]。2026-10-20）。
static PROCESS_END_ROUSED: [AtomicU64; WAIT_KINDS] = [const { AtomicU64::new(0) }; WAIT_KINDS];

/// 待ちの所が終わりの印を見て、眠らずに（または起きた後に）`-EINTR` で戻った回数の累計、種類ごと（2026-10-20。
/// `crate::syscall` の `sleep_released`）。
static WAITS_LEFT_AT_PROCESS_END: [AtomicU64; WAIT_KINDS] =
    [const { AtomicU64::new(0) }; WAIT_KINDS];

/// 待ちの所が終わりの印を見て戻ったことを数える（`crate::syscall` の `sleep_released`）。
pub fn note_wait_left_at_process_end(set: WaitSet) {
    if let Some(kind) = set.kind() {
        WAITS_LEFT_AT_PROCESS_END[kind as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// 種類ごとの、終わりの印が起こした待ちの本数と、印を見て戻った待ちの数（累計。起動時の確かめが、確かめのイメージの前後の差を
/// 出す）。
pub fn process_end_counts() -> ([u64; WAIT_KINDS], [u64; WAIT_KINDS]) {
    (
        core::array::from_fn(|kind| PROCESS_END_ROUSED[kind].load(Ordering::Relaxed)),
        core::array::from_fn(|kind| WAITS_LEFT_AT_PROCESS_END[kind].load(Ordering::Relaxed)),
    )
}

/// `PROCESS_END_WAKES` の値。`crate::syscall::futex_counts` が返し、`crate::userland` がプロセスごとの差を出す。
pub fn process_end_wakes() -> u64 {
    PROCESS_END_WAKES.load(Ordering::Relaxed)
}

/// 今のタスクが futex で眠ったとき、同じプロセス（スロット `slot`）のほかのタスクが起こしうるか（`ADR-0081` の
/// Addendum。2026-10-14）。**偽なら、眠ると誰も起こせない行き詰まりである**——`FUTEX_WAIT` は眠らずに、今までどおり
/// 137 の道へ進む（`crate::syscall::sys_futex`）。
///
/// **起こしうるのは、同じスロットで走れるタスク（`Ready`。メインは `Blocked` のまま走るので、メインの `Blocked` も
/// 走れる）か、futex 以外の理由で待っているタスクである**（後者はプロセスの外が起こせるので、起きた後に `FUTEX_WAKE` を
/// 打ちうる）。futex だけで待っているタスクは、誰かが起こすまで何もできない。見るのはユーザーのタスク（足した 1 本・池・
/// メイン）だけで、ワーカーとアイドルは数えない。**スレッドが 1 本だけのプロセスでは、必ず偽である。**
pub fn another_task_of_the_slot_could_wake(slot: usize) -> bool {
    could_be_woken_by_others(
        current_index(),
        slot,
        scheduler::state,
        scheduler::ring3_slot,
    )
}

/// futex の行き詰まりと判定したとき、輪のタスクの状態とスロットを 1 行に出す（`ADR-0081` の Addendum。2026-10-14）。
/// **行き詰まりの理由を名指しする**——どのタスクが何で待っていたかが無いと、本当の行き詰まりか判定の誤りかが読めない。
pub fn report_user_ring_for_futex_deadlock(slot: usize, address: u64) {
    let current = current_index();
    serial_line(format_args!(
        "futex: task {current} would sleep on {address:#x} in slot {slot} with no one to wake it; the user ring is: {}",
        UserRingSummary
    ));
}

/// [`report_user_ring_for_futex_deadlock`] の、輪のタスクの並び（添字・状態・スロット）。
struct UserRingSummary;

impl core::fmt::Display for UserRingSummary {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for position in 0..USER_RING_LEN {
            let task = user_ring_member(position);
            write!(
                f,
                "{}task {task} {:?} slot {}",
                if position == 0 { "" } else { "; " },
                scheduler::state(task),
                scheduler::ring3_slot(task)
            )?;
        }
        Ok(())
    }
}

/// [`another_task_of_the_slot_could_wake`] の本体（純粋な関数。ホストの単体試験が固定する）。
fn could_be_woken_by_others(
    current: usize,
    slot: usize,
    state_of: impl Fn(usize) -> TaskState,
    slot_of: impl Fn(usize) -> usize,
) -> bool {
    (0..USER_RING_LEN).map(user_ring_member).any(|task| {
        task != current
            && slot_of(task) == slot
            && match state_of(task) {
                TaskState::Ready => true,
                // **メインのタスクは `Blocked` のまま走る**（帰り先なので、`pick_next` は状態を見ずに戻る。
                // [`TaskState::Blocked`] の doc）。**メインの `Blocked` は「走れる」である。**
                TaskState::Blocked => task == MAIN_TASK,
                TaskState::Waiting(set) => set.has_a_reason_other_than_futex(),
                _ => false,
            }
    })
}

/// その状態がその合図を待っているか（`ADR-0066` の Y-b）。**所属判定を 1 箇所に集める。**
///
/// **起こす側と「待っている者が居るか」の両方がこれを通る**——**2 箇所で書くと、片方だけが
/// 集合の意味からずれる。**
fn waits_on(state: TaskState, on: Wait) -> bool {
    matches!(state, TaskState::Waiting(set) if set.contains(on))
}

/// 起こした本数の累計（W2-c-2 の計測）。**「積んだが起こさなかった」との関係で見る。**
static WAKES_ISSUED: AtomicU64 = AtomicU64::new(0);

/// 起こした本数の累計（W2-c-2）。
pub fn wakes_issued() -> u64 {
    WAKES_ISSUED.load(Ordering::Relaxed)
}

/// 合図と違う理由で待っていた者を起こした回数（W2-d+ の関係の検出器）。**本番では 0 である。**
static WOKEN_FOR_ANOTHER_REASON: AtomicU64 = AtomicU64::new(0);

/// 合図と違う理由で待っていた者を起こした回数（W2-d+）。
pub fn woken_for_another_reason() -> u64 {
    WOKEN_FOR_ANOTHER_REASON.load(Ordering::Relaxed)
}

/// タイマが起こした本数の累計（W2-d+）。
static TIMER_WAKES: AtomicU64 = AtomicU64::new(0);

/// タイマが起こした本数の累計（W2-d+）。
pub fn timer_wakes() -> u64 {
    TIMER_WAKES.load(Ordering::Relaxed)
}

/// タイマが締切より前に起こした回数（W2-d+ の関係の検出器）。**本番では 0 である。**
static TIMER_WOKE_BEFORE_DEADLINE: AtomicU64 = AtomicU64::new(0);

/// タイマが締切より前に起こした回数（W2-d+）。
pub fn timer_woke_before_deadline() -> u64 {
    TIMER_WOKE_BEFORE_DEADLINE.load(Ordering::Relaxed)
}

/// 締切を過ぎたタイマの待ちを起こす（W2-d+。`ADR-0062`）。**起こした本数を返す。**
///
/// # 呼ぶのは BSP のタイマ割り込みである
///
/// **単調なティックを進めた直後に呼ぶ**（`idt::advance_monotonic_ticks`）。**IF=0 かつ BKL の
/// 内側で、キーボードの起こしと同じ文脈である**（`irq_entry` が取っている）。
///
/// # 締切の比べ方
///
/// **`deadline <= now` で起こす。** **起きた側でも締切を見直す**（`syscall` の `sys_nanosleep`）
/// ——**早く起こされたら、また待つ。**
pub(crate) fn wake_expired_timers(now: u64) -> usize {
    let mut woken = 0;
    for index in 0..TASK_COUNT {
        // **集合からタイマの理由を引く（`ADR-0066` の Y-b）。** **`nanosleep` は 1 本の集合で
        // 待つが、引き方は集合のままにしておく**——**`poll` にタイマを入れる段階が来ても、
        // ここは変わらない。**
        let TaskState::Waiting(set) = scheduler::state(index) else {
            continue;
        };
        let Some(deadline) = set.timer_deadline() else {
            continue;
        };
        // 破壊テスト (W2-d+, timer-never-wakes): 誰も起こさない。**眠った者が戻らず、セッションが
        // 終わらない。**
        #[cfg(feature = "timer-never-wakes")]
        let expired = {
            let _ = deadline;
            false
        };
        // 破壊テスト (W2-d+, timer-wakes-before-deadline): 締切を見ずに毎ティック起こす。
        // **眠った側は締切を見直して待ち直すので、所要は変わらない**——**下の検出器でしか
        // 見えない。**
        #[cfg(feature = "timer-wakes-before-deadline")]
        let expired = true;
        #[cfg(not(any(feature = "timer-never-wakes", feature = "timer-wakes-before-deadline")))]
        let expired = deadline <= now;
        if expired {
            // **起こす前に、締切を別に確かめる（W2-d+ の関係の検出器）。** **本番では 0 である。**
            if deadline > now {
                TIMER_WOKE_BEFORE_DEADLINE.fetch_add(1, Ordering::Relaxed);
            }
            scheduler::set_state(index, TaskState::Ready);
            woken += 1;
        }
    }
    if woken > 0 {
        TIMER_WAKES.fetch_add(woken as u64, Ordering::Relaxed);
    }
    woken
}

/// 今のタスクの回復点の欄を据える（W1-b。遠征の出入りが呼ぶ）。
///
/// **`CURRENT_RECOVERY` は単一の既知のアドレスでなければならない**
/// （アセンブラが `[rip + sym]` で読む。`ADR-0060`）。**だからタスクは
/// 「値」を持ち、切り替えが入れ替える。**
pub fn note_current_recovery(value: u64) {
    let Some(index) = current_index_if_any() else {
        return;
    };
    scheduler::set_current_recovery(index, value);
}

/// [`CURRENT`] の「まだ誰も走らせていない」を表す値（S3-b-2b-2）。
///
/// # なぜ `0` を初期値にしないのか
///
/// `0` はメイン（[`TaskState::Blocked`]）である。初期値を `0` にすると、「メインを
/// 走らせている」と「まだ何も決めていない」が同じ値になる。`MAX_CPUS > 1` では AP の
/// スロットが `0` のまま残るので、誤って読めば「タスク 0 が走っている」と静かに答える。
///
/// bootstrap processor も起動時に明示的に `0` を書く（`setup_tasks`）。これで
/// `CURRENT[0] == 0` が「既定値の 0」ではなく「メインを走らせているという宣言」になる。
/// 読まれる値はすべて誰かが書いた値である。
///
/// S3-a で `TaskState::Uninitialized` を足したのと同じ判断である。
const NO_CURRENT_TASK: usize = usize::MAX;

/// 自コアの現在タスクインデックスを読む（旧 `sched.current` の読みと同じ意味）。
///
/// IF=1 のワーカーからも呼ばれるので `Relaxed` のアトミック読みにする（上の
/// [`CURRENT`] のドキュメント参照）。
fn current_index() -> usize {
    let value = CURRENT.this_cpu().load(Ordering::Relaxed);
    if value == NO_CURRENT_TASK {
        // このコアはまだタスクを割り当てられていない。S3-b-2b-2 の段階では AP はタスクを
        // 実行しないので、ここへ来るのは AP がスケジューラへ入ったことを意味する。
        // 丸めず、落とす。
        serial_line(format_args!(
            "[ERROR] task: current_index() was read on a CPU with no current task \
             (CURRENT is still the sentinel); this stage does not run tasks on application \
             processors; halting"
        ));
        common::arch::x86_64::halt_forever();
    }
    value
}

/// 自コアの現在タスクインデックスを書く（旧 `sched.current = ...` と同じ意味）。
///
/// アトミックなので `unsafe` は要らない。書きは論理的には [`schedule_switch`] の
/// IF=0 区間か起動時に限るが、それはメモリ安全性の契約ではなくスケジューリングの
/// 都合である。
fn set_current_index(next: usize) {
    CURRENT.this_cpu().store(next, Ordering::Relaxed);
}

/// 各ワーカーのスタック（ガードページ + スタック本体）。
///
/// `align(4096)` で先頭がページ境界に載り、`guard` がちょうど 1 ページになる
/// （M5-b と同じ作りで、各ワーカーのスタックにガードページを置ける）。
#[repr(C, align(4096))]
struct WorkerStack {
    guard: [u8; GUARD_SIZE],
    stack: [u8; TASK_STACK_SIZE],
}

const EMPTY_WORKER_STACK: WorkerStack = WorkerStack {
    guard: [0; GUARD_SIZE],
    stack: [0; TASK_STACK_SIZE],
};

static mut WORKER_STACKS: [WorkerStack; WORKER_COUNT] = [EMPTY_WORKER_STACK; WORKER_COUNT];

/// BSP 用アイドルタスクのスタック（ガードページ + スタック本体。W2-a）。
///
/// **大きさはワーカーと同じ [`TASK_STACK_SIZE`] にした**——**本体は `sti; hlt` のループだけで
/// 浅いが、割り込みが乗る**（ハンドラのフレームと、ここから呼ばれるハートビートは無い）。
/// **深さを測る道具は置いていない**——**W2-c で待つ者が出て、実際に眠るようになってから測る。**
#[repr(C, align(4096))]
struct BspIdleStack {
    guard: [u8; GUARD_SIZE],
    stack: [u8; TASK_STACK_SIZE],
}

static mut BSP_IDLE_STACK: BspIdleStack = BspIdleStack {
    guard: [0; GUARD_SIZE],
    stack: [0; TASK_STACK_SIZE],
};

/// BSP 用アイドルタスクのスタックの (ガードページ先頭, スタック頂点)（W2-a）。
fn bsp_idle_stack_bounds() -> (VirtAddr, VirtAddr) {
    // 静的変数のアドレスを取るだけで、読み書きはしない。
    let base = addr_of!(BSP_IDLE_STACK) as u64;
    let guard = VirtAddr::new(base).expect("a .bss address is canonical");
    let top = VirtAddr::new(base + GUARD_SIZE as u64 + TASK_STACK_SIZE as u64)
        .expect("the bsp idle stack stays within the canonical range");
    (guard, top)
}

extern "C" {
    /// BSP 用アイドルタスクの入口（`global_asm!`）。偽 `IrqContext` の RIP が指す。
    static zeikos_bsp_idle_body: u8;
}

// BSP 用アイドルタスクの入口（W2-a）。**`call` で Rust へ入る**——**`iretq` した直後の RSP は
// スタック頂点（16 の倍数）で、`call` が戻りアドレスを積むと呼ばれた側の入口で 16 の倍数 - 8 になる。**
// **戻らない。** 戻ったら `ud2` で落とす。
core::arch::global_asm!(
    ".section .text",
    ".p2align 4",
    ".globl zeikos_bsp_idle_body",
    "zeikos_bsp_idle_body:",
    "  call {body}",
    "  ud2",
    body = sym bsp_idle_main,
);

/// BSP 用アイドルタスクの本体（W2-a）。**割り込みを許して眠るだけである。**
///
/// # ロックを持ち込まない
///
/// **BKL も `Locked` も取らない。** **保持したまま `hlt` すると、次に自分が入口へ入るときに
/// 再帰取得になって止まる**（`bkl-hold-across-hlt-test` がその形を実証している）。
/// **ここは何も取らないので、その危険が構造的に無い。**
///
/// # `sti` と `hlt` を隣接させる
///
/// **[`common::arch::x86_64::enable_interrupts_and_wait`] を使う**（`ADR-0018` のチェックリスト 10）。
/// **条件を確かめてから眠る形にはしていない**——**このタスクが選ばれるのは「実行可能な者が
/// 居ない」ときだけで、起こすのは割り込みである。** **W2-c で待つ者が出たら、起こす側が
/// `Ready` にしてから割り込みを終えるので、取りこぼしは生じない**（あちらで判定を設ける）。
extern "sysv64" fn bsp_idle_main() -> ! {
    // **アセンブリから入る入口なので、先に入り方の決まりを確かめる**（2026-09-28）。
    crate::arch::x86_64::check_entry_stack_alignment("bsp_idle_main");
    loop {
        // **眠った回数を数える（W2-c-1 の計測）。** **眠る前に数える**——**起きてから
        // 数えると、起こした割り込みの中で読む値が 1 つ足りない。**
        IDLE_HALTS.fetch_add(1, Ordering::Relaxed);
        // **隔離に残るフレームを、世代が退いていれば返す**（2026-10-07。`crate::quarantine::Retire`）。隔離の道を通った
        // 破棄の後だけ印が立つ。印が無ければ BKL を取らずに通る。
        if crate::userland::quarantine_holds_frames() {
            let _bkl = crate::bkl::acquire(crate::bkl::KernelEntry::SteadyLoop);
            crate::userland::release_retired_quarantines();
            // 確かめ (2026-10-12, destroy-through-quarantine-test): 隔離を空にしたら 1 行出す。
            #[cfg(feature = "destroy-through-quarantine-test")]
            report_idle_emptied_quarantines();
        }
        // **参照が 0 になったのに、アロケータが借りられずに返せなかった共有メモリのフレームを返す**（2026-10-08。
        // `crate::shm::detach`）。印が無ければ BKL を取らずに通る。
        if crate::shm::release_pending_exists() {
            let _bkl = crate::bkl::acquire(crate::bkl::KernelEntry::SteadyLoop);
            crate::shm::release_pending();
        }
        // **`/dev/fb0` のバックバッファを、間隔が過ぎていれば画面へ転送する**（2026-10-07。`ADR-0083`）。**割り込みの中では
        // 行わない**——アイドルは Ring 0 の定常ループで、BKL を取ってから転送し、放してから `hlt` する。前景のプロセスが
        // 眠っている間（`nanosleep`）は、ここしか走る者が居ない。開いていなければ、BKL を取らずに通る。
        if crate::console::fb0_open() {
            let _bkl = crate::bkl::acquire(crate::bkl::KernelEntry::SteadyLoop);
            crate::console::present_deferred_if_due(
                crate::arch::x86_64::monotonic_ticks(),
                crate::syscall::FB0_PRESENT_INTERVAL_TICKS,
            );
        }
        // 破壊テスト (W2-c-2, idle-holds-bkl-across-hlt): BKL を取ったまま眠る。
        // **次に自分が入口へ入るときに再帰取得になって止まる**（`bkl` の検出器）。
        //
        // **`bkl-hold-across-hlt-test` は流用できない**（実測。2026-09-16）
        // ——**あちらはハートビートのループに仕込み、`init` より前に発火するので、
        // ここが観測されない。** **だから別の feature を立てた。**
        #[cfg(feature = "idle-holds-bkl-across-hlt")]
        let _held_across_halt = crate::bkl::acquire(crate::bkl::KernelEntry::SteadyLoop);
        // SAFETY: 割り込みを許して眠るだけである。ロックは 1 つも持っていない。
        // ハンドラは登録済みで、このタスクのスタックはガードページ付きである。
        unsafe { common::arch::x86_64::enable_interrupts_and_wait() };
    }
}

/// アイドルの定常経路が隔離を空にしたことを、1 行出す（2026-10-12。確かめの構成 `destroy-through-quarantine-test` だけ）。
///
/// **最後の破棄の後に、アイドルだけで隔離が空になったことを、検査が読む**（`--ring3-test frame-hog-overlapping-quarantine`）。
/// **アイドルはロガーを持たないので、スケジューラの観測行の出口（[`serial_line`]）から出す。** BKL の内側で呼ぶ。
#[cfg(feature = "destroy-through-quarantine-test")]
fn report_idle_emptied_quarantines() {
    let emptied = crate::userland::take_idle_emptied_quarantines();
    if emptied > 0 {
        serial_line(format_args!(
            "[INFO] quarantine: the BSP idle loop returned {emptied} quarantined frame(s) and the \
             quarantines are empty"
        ));
    }
}

/// コアごとの、スケジューラを通った回数（S4-c-3-2a）。
///
/// # なぜ「アイドルタスクが回った回数」を捨てたのか
///
/// S4-c-2 は AP 用アイドルタスクの専用ループ（`ap_idle_entry`）が回した回数を数えて
/// いた。S4-c-3-2a でそのループを廃したので、数える対象が無くなった。
///
/// それ以上に、あの観測量では「参加した」を示せなかった。枝 1 では AP は文脈切り替えを
/// 1 度も行わず、既存のハートビートのループがそのままアイドルタスクの本体になる。その
/// ループは早期リターンを残した構成でも同じように回るので、「スケジューラへ参加した」と
/// 「従来どおりループしている」を区別できない。「同値である間は分類の誤りが観測でき
/// ない」の形である。
///
/// 区別できる量に置き換えた。これは [`schedule_switch`] を通った回数で、早期リターンが
/// 残っている間、AP のスロットは 0 のままである（AP は `irq_entry` で手前に戻るので
/// `schedule_switch` へ到達しない）。0 であることを実測してから、次の段階で外す。
static SCHEDULE_PASSES: PerCpu<AtomicU64> = PerCpu::new([const { AtomicU64::new(0) }; MAX_CPUS]);

/// AP（スロット 1）がスケジューラを通った回数（S4-c-3-2a）。ハートビートが読む。
///
/// # 「参加」の観測の定義
///
/// 2 回のハートビートの差が正であることを「参加している」とする。「0 でないこと」では
/// 足りない。一度だけ通って止まった形を通してしまう。
///
/// 折り返しは実用上起きない（`u64`）。それでも差は `wrapping_sub` で取る。
///
/// この段階では 0 でなければならない。早期リターンがあるので AP は `schedule_switch` へ
/// 到達しない。0 でなければ、外したつもりのない経路から入っている。
pub fn ap_schedule_passes() -> u64 {
    SCHEDULE_PASSES
        .slot(AP_IDLE_TASK_OWNER)
        .map_or(0, |slot| slot.load(Ordering::Relaxed))
}

/// AP（スロット 1）が今どのタスクを走らせているか（S4-c-2）。
///
/// 「割り当てられた」の観測である。参加は [`ap_schedule_passes`] が示す。
/// sentinel のままなら、まだ何も割り当てられていない。
///
/// こちらは早期リターンの有無で変わる（sentinel から添字へ動くのは次の段階で sentinel を
/// 解いたときである）ので、到達条件として有効である。
///
/// これは表現を返す。ログへ出すのは [`ap_current_display`] のほうである。
pub fn ap_current_index() -> usize {
    CURRENT
        .slot(AP_IDLE_TASK_OWNER)
        .map_or(NO_CURRENT_TASK, |slot| slot.load(Ordering::Relaxed))
}

/// sentinel をログへ出すときの綴り（S4-c-2）。
///
/// 表示と表現は別である。表現は [`NO_CURRENT_TASK`]（`usize::MAX`）のまま変えない。
/// 変えるのは出し方だけで、`18446744073709551615` という 20 桁がハートビートの 1 行を
/// 押し広げて目視で追いにくいことへの対処である。
///
/// 綴りを 1 箇所に置くのは、sentinel を出す箇所が増えたときに揃えるためである。
/// 現時点で sentinel を値として出すのはハートビートだけで、[`current_index`] は
/// 語（`the sentinel`）で書いていて値を出さない。
const NO_CURRENT_TASK_DISPLAY: &str = "none";

/// [`ap_current_index`] をログ向けに整形する（S4-c-2）。
///
/// sentinel なら `NO_CURRENT_TASK_DISPLAY`、それ以外は添字をそのまま出す。
pub struct ApCurrent(usize);

impl core::fmt::Display for ApCurrent {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.0 == NO_CURRENT_TASK {
            formatter.write_str(NO_CURRENT_TASK_DISPLAY)
        } else {
            write!(formatter, "{}", self.0)
        }
    }
}

/// AP の現在タスクを、ハートビートへ出す形で返す（S4-c-2）。
pub fn ap_current_display() -> ApCurrent {
    ApCurrent(ap_current_index())
}

/// AP 用アイドルタスクを登録する（S4-c-2、形は S4-c-3-2a で作り替えた）。
///
/// # なぜ専用の本体とスタックを廃したのか
///
/// S4-c-2 は専用のループ（`ap_idle_entry`）と専用のスタック（`AP_IDLE_STACK`、
/// 20,480 バイト）を用意し、初期コンテキストを組んで登録していた。「登録するが誰も
/// 走らせない」段階だったので、走らせ方が決まる前に形を決めていた。
///
/// 走らせ方を決めた時点で、その形では走らないと分かった。AP の `CURRENT` へこの添字を
/// 書くと、AP の最初のティックで `schedule_switch` は「現タスク = 次タスク」になり
/// 切り替えを行わない。組んだ初期コンテキストは `set_saved_stack_pointer` に上書きされ、
/// `ap_idle_entry` へは永久に入らない。専用スタックも使われない。
///
/// bootstrap processor と同じ形に揃えた。あちらは起動コンテキストがそのままタスク 0
/// （メイン）であり、専用の本体もスタックも持たない。AP も同じで、`smp` の per-CPU
/// スタックの上を走っているループが、そのままこのタスクの本体である。
///
/// # ガードページはどこへ行ったか
///
/// 失われていない。出所が変わった。S4-c-2 は `AP_IDLE_STACK` の直下へ
/// `install_worker_guard_page` で穴を開けていた。per-CPU スタックには最初からマップしない
/// 穴が下にある（`smp::map_ap_stacks`。今は `arch::x86_64::map_ap_stacks`）。マッピングの不在で作ったガードなので、こちらのほうが
/// 解除の手数が少ない。
///
/// # 呼び出しの前提（メモリ安全性の契約ではない）
///
/// S4-c-3-2a まで `unsafe fn` だった。外した。当時の `unsafe` は
/// `install_worker_guard_page` と `build_initial_context` を呼ぶためのもので、どちらも
/// 本関数から消えたので守るべき義務が 1 つも残っていない。義務の無い `unsafe fn` は
/// 「呼ぶ側に守るものがある」と誤って伝える。積もると `unsafe` の目印そのものが読み
/// 飛ばされるので、外す。
///
/// 前提は 2 つあるが、いずれも正しさの前提であって、メモリ安全性の前提ではない。
///
/// - `smp::prepare_ap_per_cpu` より後で呼ぶこと。per-CPU スタックの範囲を読むため
///   である。これは実行時に守られている。まだなら `ap_kernel_stack_range` が `None` を
///   返し、本関数は理由を出して停止する
/// - 起動時の単一実行文脈から 1 回だけ呼ぶこと。スケジューラの静的領域へ書くため
///   である。この書き込み自体は `scheduler::init_task` が安全な関数として提供して
///   いる（添字を検査し、参照を作らずに書く）ので、義務は本関数の呼び出し側ではなく
///   あちらのモジュールにある
pub fn init_ap_idle_task() {
    // 本当に走るスタックを記述する。ここを嘘にすると、`schedule_switch` の「保存 RSP が
    // そのタスクのスタック範囲内か」の検査が、切り替えが起きたときにだけ誤って落ちる
    // （この段階では切り替えが起きないので鳴らない）。
    //
    // 実際に保存される値がこの範囲へ入ることも確かめてある。保存されるのは割り込み入口の
    // `rsp` なので、タイマのベクタが IST を使うなら範囲の外へ出る。`idt::init` が IST を
    // 割り当てるのはベクタ 8（#DF）と 14（#PF）だけで、タイマは `None` である。Ring 0 から
    // Ring 0 への割り込みではスタックが切り替わらないので、入口の `rsp` はこの通常スタックの
    // 内側にある。IST を使うベクタが増えたら、この根拠は失効する。
    let Some((bottom, top)) = crate::smp::ap_kernel_stack_range(AP_IDLE_TASK_OWNER) else {
        serial_line(format_args!(
            "[ERROR] task: the per-CPU stack for cpu {AP_IDLE_TASK_OWNER} is not mapped yet; \
             init_ap_idle_task must run after smp::prepare_ap_per_cpu; halting"
        ));
        common::arch::x86_64::halt_forever();
    };
    scheduler::init_task(
        AP_IDLE_TASK,
        Task {
            // `saved_stack_pointer` は 0 のままにしてある。メイン（タスク 0）と同じ形で、この
            // タスクは登録された時点で既に走っている。
            //
            // 「読まれる前に必ず書かれる」は条件つきである（S4-c-4-2 で判明）。成り立つ
            // のは、この AP の `CURRENT` がこのタスクのままである間だけである。
            // `schedule_switch` は `set_saved_stack_pointer(current, ...)` を `pick_next` より前に
            // 行うので、`current` がこのタスクなら確かに先に埋まる。ところが `CURRENT` を
            // 外から別のタスクへ移されると、このタスクは切り替え先になり、0 のままの
            // `saved_stack_pointer` が読まれる。実際に踏んだ——`smp-ap-runs-preemptive-demo` +
            // `sched-ignore-bootstrap-tripwire` では `setup_preemptive_tasks` が
            // `set_current_index(0)` を呼ぶので AP の `CURRENT` が 0 になり、次の
            // `pick_next` がこのタスクを選んだ時点で範囲検査が停止する。
            //
            // 停止するのは正しい。0 は本当にこのタスクのスタックの外である。ここで書いて
            // おくのは、「必ず書かれる」を無条件と読まないためである。
            stack_top: top,
            stack_bottom: bottom,
            // **スタックの上端で埋める（W1-c-3c）。** **以前は `EMPTY_TASK` の 0 のままで、
            // AP で切り替えが起きる構成（`smp-stimulus-*`）では TSS.RSP0 へ 0 を書いていた**
            // ——**AP は Ring 3 を走らせないので害は出ていなかった。** **W1-b でメインのタスクに
            // 踏んだのと同じ形である。** **切り替えが 0 を拒むようにしたので、先に埋める。**
            kernel_entry_stack_top: top,
            // `Ready` にしておく。`pick_next` が巡回の候補にしないので選ばれないが、
            // 落ち先としては選ばれる（`default_task_for`）。
            state: TaskState::Ready,
            // 担当は AP である。これが第 1 層の実体で、AP がワーカーを選べない理由でもある。
            owner: AP_IDLE_TASK_OWNER,
            ..EMPTY_TASK
        },
    );
    serial_line(format_args!(
        "task: registered the AP idle task as index {AP_IDLE_TASK} owned by cpu \
         {AP_IDLE_TASK_OWNER} on its per-CPU stack [{bottom:#x}, {top:#x}); the application \
         processor adopts it at bring-up and schedules on it from then on"
    ));
}

/// デモ後のワーカーを実行可能へ戻す（S4-c-4-3、`sched-keep-workers-runnable`）。
///
/// # これは増幅器であって、単独では何も主張しない
///
/// 本番の判断（[`pick_next`] の 2 層、`CURRENT` の更新、スイッチの機序）には触らない。
/// 触るのはワーカーの状態だけで、既定ビルドにこの経路は無い。
///
/// これだけ入れても何も起きない。bootstrap processor がデモ後もワーカーを巡回し続ける
/// ようになるだけで、第 1 層が AP を弾くので競合しない。主張が生まれるのは
/// `sched-ignore-owner` と組んだときで、そこで初めて AP がワーカーを取り、2 コアが
/// 同じ集合を奪い合う。`bkl-widen-entry-window-test` と同じ位置づけである。
///
/// # なぜ締切を止める形にしなかったのか
///
/// `on_timer_tick` の締切分岐を無効にすると、起動が進まない。[`run_preemptive_demo`] は
/// ワーカーが実行不可になることで戻るので、締切を止めると bootstrap processor がデモから
/// 戻らず、その後ろにある AP の起動へ到達しない。AP が起動しなければウィンドウも生まれない。
/// そこでデモは普通に終わらせ、AP が起動した後で戻す形にした。
///
/// # ウィンドウの長さ
///
/// 戻した後はずっと開いている。`demo_active` は既に `false` なので締切分岐は走らず、
/// 誰もワーカーを `Blocked` へ戻さない。一度きりの短いウィンドウを狙う構成と違い、取り逃しにくい。
#[cfg(feature = "sched-keep-workers-runnable")]
pub fn rearm_workers_for_smp_stimulus() {
    let _guard = common::critical::InterruptGuard::enter();
    for w in 0..WORKER_COUNT {
        scheduler::set_state(1 + w, TaskState::Ready);
    }
    serial_line(format_args!(
        "task: stimulus: the {WORKER_COUNT} demo workers are runnable again after the \
         application processors came up; this amplifies contention but asserts nothing on its own"
    ));
}

/// このコアの `CURRENT` を、自分の既定タスクにする（S4-c-3-2b）。
///
/// AP が本番の世界へ移った直後に 1 回だけ呼ぶ。sentinel を解く唯一の箇所である。
///
/// # 呼び出しの前提
///
/// - BKL を保持した状態で呼ぶこと（`KernelEntry::ApBringUp`）。`CURRENT` は共有物で、
///   書く時点で bootstrap processor が走っている
/// - 自コアのタイマを開ける前に呼ぶこと。開けた後だと、解く前にティックが来て
///   `current_index` が sentinel を読んで停止しうる
pub fn adopt_idle_task_on_this_cpu() {
    let cpu = common::percpu::cpu_id();
    set_current_index(default_task_for(cpu));
}

/// AP 用アイドルタスクの担当コア。`MAX_CPUS = 2` の前提でスロット 1 である。
///
/// 上げるときに要る作業は ADR-0026 の「条件つきの安全」。
const AP_IDLE_TASK_OWNER: usize = 1;

extern "C" {
    /// ワーカー本体（`global_asm!` で定義）。偽 `IrqContext` の RIP が指す。
    static zeikos_worker_body: u8;
}

/// 観測用のシリアル（PC では COM1）へ 1 行書く小さな補助。デモの出力はメインループの外の複数文脈から
/// 出るので、確保もロガーも BKL も介さずにシリアルへ直接書く（ADR-0019 §4、パニック
/// 経路と同じ作法）。
fn serial_line(args: core::fmt::Arguments) {
    let mut serial = open_direct_serial();
    let _ = writeln!(serial, "{args}");
}

/// GPR 照合デモを走らせてよいコアか確かめる（S3-a）。走れないなら停止する。
///
/// # なぜ要るのか。[`GPR_BUF`] が per-CPU ではない
///
/// [`GPR_BUF`] はワーカー A / B で共有され、排他はワーカー本体の `global_asm!` 内の生
/// `cli`…`sti` である。`cli` が止められるのは同一コアの割り込みだけなので、別のコアで
/// 走るタスクからの並行アクセスは防げない。
///
/// per-CPU 化はできない。あの区間では 15 本の GPR 全部が検査対象のパターンを保持して
/// おり、アドレス計算に使えるレジスタが 1 本も無い（だから rip 相対で触っている）。
/// 自コアのスロットを選ぶには GS 相対か集約ブロック形式が要るが、どちらも現時点では
/// 無い（`deferred-decisions.md` の `GPR_BUF` の項目）。
///
/// 配列にして `MAX_CPUS` 本持たせるだけでは解決しない。rip 相対のままだと全コアが
/// スロット 0 を叩くので、per-CPU 化が済んだように見えて共有のままになる。そこで形を
/// 変える代わりに、前提が破れたら落ちる形にしてある。
///
/// # この検査の性格
///
/// 現在は常に成立する。`MAX_CPUS = 1` で [`common::percpu::cpu_id`] が常に `0` を返す
/// ためである。目的は AP がタスクを実行し始めた段階で落ちることであって、今なにかを
/// 検出することではない。
///
/// 破壊テストでの確認は現時点では構成できない。`cpu_id()` に非 `0` を返させる手段がまだ無い。
/// S3-b で `cpu_id()` が実 ID を返すようになった時点で構成可能になるので、S3-b の
/// 到達条件に入れてある（`roadmap.md`）。`smp::trampoline_frame()`（今は `arch::x86_64::trampoline_frame()`）や
/// `irq::mask_all()` と同じ扱いである。
fn require_bootstrap_processor(what: &str) {
    // 破壊テスト (percpu-fake-nonzero-cpu-id): この tripwire が見る値だけを偽る（S3-a）。
    //
    // `cpu_id()` そのものを偽る形は S3-b-2a で使えなくなった。`cpu_id()` が GDTR 由来に
    // なったので、「`cpu_id()` は 1 と言うが GDTR はスロット 0 を指している」は本物の
    // 不整合であり、`gdt::init` の読み戻しがこの tripwire より前に検出して停止する。
    // より基本的な検査が先に働く。
    //
    // したがって破壊テストは tripwire が読む値に限定する。そうしないと、「tripwire の分岐が
    // 働くこと」ではなく「GDT の読み戻しが働くこと」を確かめてしまう。何を確かめたいかで
    // 破壊テストの位置が決まる。
    #[cfg(feature = "percpu-fake-nonzero-cpu-id")]
    let cpu = 1usize;
    #[cfg(not(feature = "percpu-fake-nonzero-cpu-id"))]
    let cpu = common::percpu::cpu_id();
    // 破壊テスト (sched-ignore-bootstrap-tripwire): この見張りを外す（S4-c-4-2）。
    //
    // 単独では意味を持たない。`smp-ap-runs-preemptive-demo` と組んで初めて「AP がデモを
    // 実際に走らせる」形になり、そこで二重選択のウィンドウが生まれる。S4-c-4-1 は逆にこの見張りが
    // 在ることを要求するので、同じ起動では両立しない。
    #[cfg(feature = "sched-ignore-bootstrap-tripwire")]
    let _ = cpu;
    #[cfg(not(feature = "sched-ignore-bootstrap-tripwire"))]
    if cpu != 0 {
        serial_line(format_args!(
            "task: {what} may only run on the bootstrap processor (cpu 0), but cpu_id()={cpu}; \
             GPR_BUF is shared and its asm exclusion is a bare cli, which cannot keep another \
             core out; halting"
        ));
        common::arch::x86_64::halt_forever();
    }
}

/// あるワーカーのスタックのガードページを unmap する（M5-b と同じ機構）。
///
/// **本体は [`crate::arch::x86_64::stack::install_guard_page`] にある**（S12 前の対策の C で寄せた）。
/// **カーネルスタック側と同じ 1 本を通る**——**分けていたときに、分割の対処が
/// あちらにしか入らず、イメージが育ったときにこちらが止めた。**
///
/// # Safety
///
/// 自前のページテーブルへ切り替え済みで、`guard_virt` がワーカースタックの
/// 直下のページであること。
unsafe fn install_worker_guard_page(
    guard_virt: VirtAddr,
    worker: usize,
    allocator: &mut crate::frame_allocator::FrameAllocator,
) {
    // SAFETY: 呼び出し元の契約をそのまま渡す。
    unsafe {
        crate::arch::x86_64::install_guard_page(
            guard_virt,
            crate::arch::x86_64::GuardedStack::Worker(worker as u8),
            allocator,
            "task",
            "the worker guard page",
            &mut serial_line,
        );
    }
}

/// ワーカースタックの (ガードページ先頭, スタック頂点) を返す。
fn worker_stack_bounds(index: usize) -> (VirtAddr, VirtAddr) {
    // SAFETY: 静的配列のアドレスを取るだけ。読み書きはしない。
    let block = unsafe { addr_of!(WORKER_STACKS[index]) };
    let base = block as u64;
    let guard = VirtAddr::new(base).expect("a .bss address is canonical");
    let top = VirtAddr::new(base + GUARD_SIZE as u64 + TASK_STACK_SIZE as u64)
        .expect("the worker stack stays within the canonical range");
    (guard, top)
}

/// 協調的マルチタスクのデモと検証を実行する（M5-c）。
///
/// メイン（タスク 0）が 2 本のワーカーを起動し、初回スイッチで往復を始める。
/// 両ワーカーが終了するとメインへ戻り、会計を閉じて戻る。呼び出し後、起動
/// シーケンスは続行する（タイマループへ進む）。
// yield-in-critical のビルドでは fail-fast で halt するため、その先の会計が
// 到達不能になる。回帰チェック専用のビルドなので許容する。
#[cfg_attr(feature = "task-switch-yield-in-critical", allow(unreachable_code))]
pub fn run_cooperative_demo(allocator: &mut crate::frame_allocator::FrameAllocator) {
    require_bootstrap_processor("the cooperative demo");
    // SAFETY: 起動時の単一実行文脈。まだ誰もスケジューラを触っていない。
    unsafe {
        setup_tasks(allocator);
    }

    serial_line(format_args!(
        "task: starting cooperative demo with {WORKER_COUNT} workers, \
         {ROUNDS_PER_WORKER} rounds each"
    ));

    // yield-in-critical の破壊テストでの確認: InterruptGuard を保持したまま yield を
    // 呼び、on_yield のガードが fail-fast することを確かめる。戻らない。
    #[cfg(feature = "task-switch-yield-in-critical")]
    {
        serial_line(format_args!(
            "task: (yield-in-critical) acquiring an InterruptGuard, then yielding on purpose"
        ));
        let _guard = common::critical::InterruptGuard::enter();
        yield_now();
        serial_line(format_args!(
            "[ERROR] task: yield returned while holding a guard; the yield guard did not fire; halting"
        ));
        common::arch::x86_64::halt_forever();
    }

    // 初回スイッチ。メインの文脈がここで保存され、ワーカー A へ入る。両ワーカー
    // が終了すると、この int から戻ってくる。
    #[cfg(not(feature = "task-switch-yield-in-critical"))]
    yield_now();

    // --- 会計を閉じる ---
    // ワーカーは終了済みで、実行中はメインだけ。フィールド単位で読む
    // （配列全体への参照を作らない。S0-b）。
    let switches = scheduler::switches();
    let resume_sum: u64 = (0..TASK_COUNT).map(scheduler::resumes).sum();
    // ワーカーは rounds_left が 0 になっているはず。走った回数は
    // ROUNDS_PER_WORKER。
    let a_rounds = scheduler::rounds_left(1) == 0;
    let b_rounds = scheduler::rounds_left(2) == 0;
    let accounting_ok = switches == resume_sum && a_rounds && b_rounds;
    serial_line(format_args!(
        "task: demo finished. switches={switches}, sum(resumes)={resume_sum}, \
         A done={a_rounds}, B done={b_rounds}, accounting balanced={accounting_ok}"
    ));
    if !accounting_ok {
        serial_line(format_args!(
            "[ERROR] task: accounting did not balance (a switch did not resume a task, or a \
             worker did not finish); halting"
        ));
        common::arch::x86_64::halt_forever();
    }

    // RSP0 の確認（§2.2）。スイッチのたびに on_yield が
    // set_active_kernel_entry_stack_top → 読み戻しで
    // 一致を確かめており（不一致なら即 halt）、ここまで来た時点で全スイッチで
    // 一致していたことになる。最後のスイッチはメインへ戻ったので、現在の
    // TSS.RSP0 はメインのスタック頂点のはずである。それを読み戻して示す。
    let main_top = crate::arch::x86_64::kernel_stack_range().top.as_u64();
    let entry_top = active_kernel_entry_stack_top();
    serial_line(format_args!(
        "task: TSS.RSP0 tracked every switch; now {entry_top:#x} (main stack top {main_top:#x}, \
         match={})",
        entry_top == main_top
    ));

    serial_line(format_args!("task: cooperative switch verified"));
}

/// タスク表を初期化し、2 本のワーカーを起動する。
///
/// # Safety
///
/// 起動時の単一実行文脈から 1 回だけ呼ぶこと。自前のページテーブルへ切り替え
/// 済みであること（ガードページの unmap に使う）。
unsafe fn setup_tasks(allocator: &mut crate::frame_allocator::FrameAllocator) {
    let entry = addr_of!(zeikos_worker_body) as u64;

    // タスク 0 = メイン。実行中なので saved_stack_pointer は初回 yield で埋まる。
    // メインのスタック頂点は通常のカーネルスタック（RSP0 用）。
    let main_top = crate::arch::x86_64::kernel_stack_range().top.as_u64();

    set_current_index(0);
    scheduler::set_switches(0);
    scheduler::init_task(
        0,
        Task {
            stack_top: main_top,
            stack_bottom: crate::arch::x86_64::kernel_stack_range().bottom.as_u64(),
            // **遠征に入っていないタスクの RSP0 はカーネルスタック頂点である**
            // （W1-b）。**`EMPTY_TASK` の 0 のままにすると、メインへ戻る切り替えが
            // TSS へ 0 を書く**——**実測で踏んだ**（`TSS.RSP0 ... now 0x0 ...
            // match=false`。起動ログの突き合わせが検出した）。
            kernel_entry_stack_top: main_top,
            // メインはワーカーが尽きたときだけ戻る。終了済みではない。
            state: TaskState::Blocked,
            ..EMPTY_TASK
        },
    );

    for w in 0..WORKER_COUNT {
        let (guard, top) = worker_stack_bounds(w);
        // SAFETY: 起動時、自前のページテーブル上。ワーカースタックの直下 1
        // ページをガードページにする。
        unsafe {
            install_worker_guard_page(guard, w, allocator);
        }
        // SAFETY: top は今ガードページを設けたワーカースタックの頂点で、
        // まだ誰も使っていない。16 バイト境界（4KiB 境界）に載っている。
        let saved_stack_pointer = unsafe { build_initial_context(top, entry) };
        // タスク固有の base。A=0xA1A1_0000、B=0xB2B2_0000 のように区別する。
        let base = 0xA1A1_0000u64 + (w as u64) * 0x1111_0000;
        scheduler::init_task(
            1 + w,
            Task {
                saved_stack_pointer,
                stack_top: top.as_u64(),
                // 使えるスタックの下端はガードページの直上。
                stack_bottom: guard.as_u64() + GUARD_SIZE as u64,
                // **初期値はカーネルスタック頂点である**——**遠征に入って
                // いないタスクの RSP0 がそれである。**
                kernel_entry_stack_top: top.as_u64(),
                excursion_depth: 0,
                page_table_root: 0,
                current_recovery: 0,
                state: TaskState::Ready,
                // BSP のワーカーである。`GPR_BUF` に触るので AP へ渡さない
                // （ADR-0023 Addendum §5。タスクのコア間移動を実装しない）。
                owner: common::percpu::BOOTSTRAP_PROCESSOR_SLOT,
                ring3_slot: 0,
                base,
                rounds_left: ROUNDS_PER_WORKER,
                iterations: 0,
                resumes: 0,
            },
        );
    }

    // **足した 1 本のカーネルスタックにもガードページを設ける（W1-c-4）。** **設けるにはアロケータが要り、
    // 預ける前に設けられるのはここである**（ワーカーと同じ）。
    // **既定の起動でも設ける（`ADR-0063` の (a)）**——**起動ログに 2 行増える。**
    // **2026-11-30 から、切り離しのタスクの本数だけ張る**（1 本なら以前と同じ 1 枚で、名前も同じである）。
    for (index, name) in RING3_GUARD_NAMES.iter().enumerate() {
        let (guard, _) = ring3_task_stack_bounds(index);
        // SAFETY: 起動時、自前のページテーブル上。切り離しの `index` 本目のスタックの直下 1 ページで、以後ここへ
        // 正規のアクセスは無い。要素ごとに別のページである（`align(4096)` の構造体を並べた配列）。
        unsafe {
            crate::arch::x86_64::install_guard_page(
                guard,
                crate::arch::x86_64::GuardedStack::Ring3Task(index as u8),
                allocator,
                "task",
                name,
                &mut serial_line,
            );
        }
    }

    // **BSP 用アイドルタスクを足す（W2-a。`ADR-0061` の決定 2）。**
    //
    // **登録するだけで、誰も選ばない**——**`pick_next` の巡回にも落ち先にも入っていない。**
    // **S4-c-2 で AP 用アイドルを入れたときと同じ形である。**
    {
        let (guard, top) = bsp_idle_stack_bounds();
        let bottom = guard.as_u64() + GUARD_SIZE as u64;
        // SAFETY: 起動時、自前のページテーブル上。このスタックの直下 1 ページで、以後ここへ
        // 正規のアクセスは無い。
        unsafe {
            crate::arch::x86_64::install_guard_page(
                guard,
                crate::arch::x86_64::GuardedStack::BspIdle,
                allocator,
                "task",
                "the bsp idle task guard page",
                &mut serial_line,
            );
        }
        let entry = addr_of!(zeikos_bsp_idle_body) as u64;
        // SAFETY: top は今ガードページを設けた静的スタックの頂点で、まだ誰も使っていない。
        // 4KiB 境界（`align(4096)` の構造体の末尾）に載っている。
        let saved_stack_pointer = unsafe { build_initial_context(top, entry) };
        scheduler::init_task(
            BSP_IDLE_TASK,
            Task {
                saved_stack_pointer,
                stack_top: top.as_u64(),
                stack_bottom: bottom,
                // **遠征に入っていないタスクの RSP0 はカーネルスタック頂点である**（W1-c-3c の 0 の関所）。
                kernel_entry_stack_top: top.as_u64(),
                // **`Ready` にしておく。** **選ばれないのは `pick_next` の範囲によるもので、
                // 状態が理由ではない**（AP 用アイドルと同じ）。
                state: TaskState::Ready,
                owner: common::percpu::BOOTSTRAP_PROCESSOR_SLOT,
                ..EMPTY_TASK
            },
        );
        serial_line(format_args!(
            "task: registered the bsp idle task as index {BSP_IDLE_TASK} owned by cpu \
             {} on its own stack [{bottom:#x}, {:#x}); nothing picks it yet (W2-a)",
            common::percpu::BOOTSTRAP_PROCESSOR_SLOT,
            top.as_u64()
        ));
    }

    // **スレッドのタスクの池を足す（M3a。`ADR-0085` の決定 2）。**
    //
    // **ガードページを張り、スタックの範囲だけを登録する**——**`Uninitialized` のままで、起こすのは `clone` の
    // 入口を入れる段からである**（足した 1 本を `start_ring3_task` が起こすのと同じ形）。**担当は BSP である**
    // （`EMPTY_TASK` の既定。`ADR-0085` の決定 5）。
    for (index, name) in THREAD_GUARD_NAMES.iter().enumerate() {
        let (guard, _) = thread_task_stack_bounds(index);
        // SAFETY: 起動時、自前のページテーブル上。このスタックの直下 1 ページで、以後ここへ
        // 正規のアクセスは無い。
        unsafe {
            crate::arch::x86_64::install_guard_page(
                guard,
                crate::arch::x86_64::GuardedStack::Thread(index as u8),
                allocator,
                "task",
                name,
                &mut serial_line,
            );
        }
        scheduler::init_task(THREAD_TASK_FIRST + index, registered_thread_task(index));
    }
    serial_line(format_args!(
        "task: registered {THREAD_TASKS} thread task(s) as index {THREAD_TASK_FIRST}..={} owned by cpu {} on \
         their own stacks; nothing starts them yet (M3a)",
        TASK_COUNT - 1,
        common::percpu::BOOTSTRAP_PROCESSOR_SLOT
    ));
}

/// 協調的 yield。専用ベクタへソフトウェア割り込みを出す（[`raise_yield_interrupt`]）。
///
/// 切り替えの機序はモジュールの doc が正である。ここには複製しない。
///
/// この関数に固有なのは 2 点だけである。
///
/// - 次に自分が選ばれると、この `int` の直後へ戻る。呼び出し側から見ると
///   `yield_now()` が長く掛かったように見える
/// - ガードの判定は [`on_yield`] 側で行う（`int` を通る全 yield を覆うため）
#[inline(always)]
pub fn yield_now() {
    // **池のスレッドのタスクは、BKL を持ったまま譲らない（M3a。2026-10-14）。** 譲った先でプロセスが終わると、
    // 呼び手の枠は捨てられて `Drop` が走らない（[`finish_threads_of_slot`]）。BKL のガードが残っていれば二度と解かれない。
    // `InterruptGuard` は `on_yield` の深さの検査が止める。BKL は深さに数えないので、ここで別に見る——**割り込みを起こす前
    // （呼び手の文脈）で見る**。`on_yield` の中では、yield の割り込みの入口が自分で BKL を取っているので見分けられない。
    if let Some(index) = current_thread_index() {
        if crate::bkl::held_by_this_cpu() {
            report_thread_yield_with_bkl(index);
        }
    }
    raise_yield_interrupt();
}

/// yield ベクタが届いたときに `irq_entry` から呼ばれ、次に使う RSP を返す。
///
/// `current_sp` は現タスクの `IrqContext` 先頭（`irq_entry` に渡る `context`）
/// で、現タスクの保存 RSP として記録する。
///
/// `Locked` / `InterruptGuard` を保持したまま yield してはならない。保持したまま
/// 切り替えると、別タスクがクリティカルセクションの途中で走る。判定は critical nesting
/// depth で行い、IF は見ない（ADR-0019 §5、yield は IF=0 から正当に呼ばれうる）。
pub fn on_yield(current_sp: u64) -> u64 {
    // 保持中の yield を fail-fast する。int ゲート自身が積んだぶんは
    // InterruptGuard ではないのでカウンタには乗らない。したがってここが 0 で
    // なければ、呼び出し側が Locked / InterruptGuard を保持している。
    if critical_nesting_depth() != 0 {
        serial_line(format_args!(
            "[ERROR] task: yield called while holding a Locked/InterruptGuard \
             (critical nesting depth = {}). yielding here would run another task inside a \
             critical section; halting",
            critical_nesting_depth()
        ));
        common::arch::x86_64::halt_forever();
    }
    schedule_switch(current_sp)
}

/// 池のスレッドのタスクが、BKL を持ったまま譲った（M3a。2026-10-14）。**止める。**
#[inline(never)]
#[cold]
fn report_thread_yield_with_bkl(index: usize) -> ! {
    serial_line(format_args!(
        "[ERROR] thread: pool index {index} yielded while holding the BKL; its frames may be dropped without Drop \
         when the process ends, so a thread task releases the BKL before every yield; halting"
    ));
    common::arch::x86_64::halt_forever();
}

/// timer（IRQ0）のティックで `irq_entry` から呼ばれ、プリエンプティブに切り替える
/// （M5-d）。yield と同じ `schedule_switch` 中核へ合流する。
///
/// 明示 yield と違い、critical 区間中なら fail-fast せずスキップする。timer が割り込む
/// のは呼び出し側のバグではない。ただし今は譲るべきでないので現 RSP を返してプリエンプト
/// しない。もっとも、`InterruptGuard` は cli してから深さを増やすので
/// `depth>0 ⟹ IF=0 ⟹ timer は配送されない`（ADR-0019 §5）。このスキップは、その構造的
/// 保証が崩れたときの防御である（`task-preempt-in-critical` で実際に崩して発火させる）。
pub fn on_timer_tick(current_sp: u64) -> u64 {
    // 防御的スキップ。critical 区間中はプリエンプトせず現タスクを続行する。
    // 既定ビルド（と feature 下で arm されていないとき）はここで守る。
    #[cfg(not(feature = "task-preempt-in-critical"))]
    if critical_nesting_depth() != 0 {
        return current_sp;
    }
    // preempt-in-critical の破壊テストでの確認では、サボタージュが arm されている間だけこの
    // 防御を bypass して、cli 落とし（IF=1 のまま）と併せてプリエンプトをクリティカル
    // 区間へ食い込ませる。arm ウィンドウの外（デモ開始など）は通常どおり守るので startup
    // レースが起きない（かつては大域的に外していた。verification-coverage 参照）。
    #[cfg(feature = "task-preempt-in-critical")]
    if critical_nesting_depth() != 0 && !common::critical::sabotage_armed() {
        return current_sp;
    }

    // set と store のウィンドウ（ワーカーが 15 GPR を保持している区間）でプリエンプト
    // したかを数える（条件1）。この回数が 0 なら統計的レジスタ検証は何も
    // 検証していない。
    // SAFETY: 読み取りのみ。ワーカー本体が rip 相対で書くフラグ。
    if unsafe { core::ptr::read_volatile(addr_of!(IN_GPR_WINDOW)) } != 0 {
        PREEMPT_IN_WINDOW.fetch_add(1, Ordering::Relaxed);
    }

    // 締切に達したらワーカーを実行不可にする。次の pick_next がメインを選ぶ。
    if scheduler::demo_active() && timer_ticks() >= scheduler::demo_deadline() {
        for w in 0..WORKER_COUNT {
            // 締切で止めるだけで、ラウンドを終えたわけではない。
            scheduler::set_state(1 + w, TaskState::Blocked);
        }
        scheduler::set_demo_active(false);
    }

    schedule_switch(current_sp)
}

/// スイッチの中核（yield と timer が共有）。現タスクの RSP を保存し、次タスクを
/// 選び、RSP0 を更新して次タスクの RSP を返す。次が現タスクと同じなら何もしない。
fn schedule_switch(current_sp: u64) -> u64 {
    // このコアがスケジューラを通った回数（S4-c-3-2a）。`current_index()` より前で
    // 数える。あちらは sentinel を読むと停止するので、後ろに置くと「入ったが数えられて
    // いない」が生じる（`smp-ap-no-sentinel-clear` の破壊テストはまさにその形で止まる）。
    SCHEDULE_PASSES.this_cpu().fetch_add(1, Ordering::Relaxed);
    let current = current_index();
    scheduler::set_saved_stack_pointer(current, current_sp);

    // 破壊テストでの確認 (ii): RSP の差し替えを省く。現タスクの RSP を返すのでスイッチが
    // 起きず、同じタスクが回り続ける。デモの会計・進捗で検出する。
    #[cfg(feature = "task-switch-no-swap")]
    {
        return current_sp;
    }

    #[cfg(not(feature = "task-switch-no-swap"))]
    {
        let cpu = common::percpu::cpu_id();
        // `CURRENT` を読むのはここ 1 回だけである。同じスナップショットをフィルタ
        // （[`pick_next`]）と検出器（[`report_double_selection`]）の両方へ渡す。
        //
        // 読み直さない理由は、検出器の根拠を明確にするためである。別々に読むと、
        // フィルタが見た状態と検出器が見た状態が違いうる。そうなると「フィルタが通した
        // のに検出器が鳴った」が、守りの破れなのか読んだ時点のずれなのかを区別できない。
        // 1 回の読みから両方を導けば、その曖昧さが構造的に無くなる。
        //
        // BKL の内側なので実害は無いはずだが、「無いはず」に依らない形にしてある
        // （借りている保証を減らす）。
        let currents = current_indices();
        // `owners` も 1 回だけ読み、`pick_next` と下の観測の両方へ渡す
        // （`currents` と同じ理由。上のコメント）。
        let owners = scheduler::owners();
        // **状態は配列にコピーせず、添字から引く関数を渡す（M3a。2026-10-13）。** **配列（`scheduler::states()`）を
        // ここに置くと、その 720 バイトがこの枠に乗り、Ring 3 の最中のティックがこの枠を遠征スタックに載せる**——
        // 池の 4 本で配列が 288 バイト伸びたことで、ティックの経路の高水位がシステムコールの経路を越え、`bss-test` の
        // 遠征スタックの高水位の行がティックの有無で揺れた（実測。2914 と、値で 3312、参照で 3232）。
        let next = pick_next(scheduler::state, &owners, currents, cpu, current);
        // 第 1 層の実証（S4-c-4-2）。自コアが担当していないタスクを選んだら 1 度だけ
        // 出す。本番では鳴らない。第 1 層が候補から外し、落ち先も定義上自コアの担当だ
        // からである（`default_task_for`）。
        //
        // 検出器とは別の事象を見ている。あちらは「他コアが今走らせているタスクを選んだ」、
        // こちらは「自分のものでないタスクを選んだ」である。前者は後者を含むが逆は含ま
        // ない。他コアがまだ走らせていないよそのタスクを選ぶ形は、こちらだけが捉える。
        report_foreign_task_adoption(next, cpu, &owners);
        // 検出器（S4-c-3-2b）。2 層とも迂回されたときだけ鳴る。
        //
        // BKL の内側である。`irq_entry` が入口で取っており、ここはその中である。
        //
        // **「BKL の外の行は判定に使えない」（S4-b-4）は、この位置を選んだ理由の
        // 1 つだった。** **`ADR-0059` でロックを入れたので、その理由は失効した。**
        // **位置は変えない**——**ここに在るべき理由は「フィルタより後」であって、
        // 混線ではない**（下の段落）。
        //
        // フィルタより後に置く。フィルタが効いていればここは通らないので、鳴ったこと
        // 自体が「フィルタが通さなかったはずのものが通った」を意味する。
        report_double_selection(next, cpu, &currents);
        report_layer_two_skip();
        // 走らせるべき相手がいない（=現タスクのまま）なら何もしない。デモ後の
        // ハートビート区間（実行可能なワーカーが無い）ではここに来て no-op になる。
        if next == current {
            return current_sp;
        }
        // 破壊テスト (W1-c-4, task-switch-holds-back-ring3-task): 出る側が遠征の最中なら、足した 1 本へ
        // 切り替えない。**2 本は交互には走るが、2 本とも Ring 3 に居る間は進まない**——**判定 1
        // （遠征の最中の切り替えが両方 1 以上）だけを落とす形である。** **他の判定は通るはずである**
        // （先に起動した 1 本はメインが待っている間に進み、もう 1 本の間は止まっているので後に終わる）。
        #[cfg(feature = "task-switch-holds-back-ring3-task")]
        if detached_index_of(next).is_some() && scheduler::excursion_depth(current) != 0 {
            return current_sp;
        }
        // **アイドルを選んだ回数を数える（W2-c-1 の計測）。** **早い戻りより後に置く**
        // ——**`next == current` で戻る形を数えると、「選び直した」ではなく
        // 「既に乗っている」を数えてしまう。**
        //
        // **BSP のぶんだけ数える**——**AP のアイドルは最初から `CURRENT` に入っているので、
        // 選び直しは起きない**（上の早い戻りで帰る）。
        if next == BSP_IDLE_TASK {
            IDLE_SELECTIONS.fetch_add(1, Ordering::Relaxed);
        }
        // **遠征の最中に出たかを数える（W1-c-4 の計測）。**
        count_switch_out_of_excursion(current);

        // スタックが混ざっていないこと。次タスクの保存 RSP がそのタスクの
        // スタック範囲内にあること（範囲外なら別タスクのスタックを指している）。
        //
        // # W1-b で「広げる」ではなく「付け替え」にした（`ADR-0060`）
        //
        // **遠征中のタスクの `saved_stack_pointer` は遠征スタックの中に在る。**
        // **カーネルスタックだけを見ていると、W1-c でここに当たる。**
        //
        // **「カーネルスタック ∪ 遠征スタック全部」へ広げると、主張が鈍る。**
        // **代わりに深さで付け替える**——**深さ 0 ならカーネルスタック、深さ `n`
        // ならそのタスクの深さ `n` の遠征スタックである。**
        //
        // **主張は鋭くなっている。** **広げる前が「自分のカーネルスタックに
        // 在る」だったのに対し、いまは「自分の、いまの深さのスタックに在る」を
        // 見る**——**深さとスタックが食い違っている形も検出する。**
        // **失ったのは「遠征中のタスクは中断されない」だけで、それは W1 が
        // 合法にするものである。**
        //
        // **既定の起動では必ず深さ 0 である**——**遠征中に切り替えが起きない。** **W1-c-4 の
        // `concurrent-test` では、深さ 1 のタスクへ切り替える**（遠征スタックの範囲を引く側を通る）。
        let next_sp = scheduler::saved_stack_pointer(next);
        let next_depth = scheduler::excursion_depth(next);
        //
        // **W1-c-3b で数え方を直した。** **欄は「入っている遠征の数」で、0 ならカーネル
        // スタック、`n` なら添字 `n - 1` の遠征スタックである**（[`expected_stack`]）。
        // **W1-b はここで添字 `n` を引いていた**——**入口が増やす前の数を控えていたので、
        // 子の遠征の最中だけが合っていた**（`ADR-0060` の W1-c-3 の Addendum の表）。
        let (next_bottom, next_top) = match expected_stack(next_depth) {
            ExpectedStack::Kernel => (scheduler::stack_bottom(next), scheduler::stack_top(next)),
            ExpectedStack::Excursion { index } => {
                // **入る側のタスクの置き場で引く（W1-c-3。M3a で置き場に）。** 今のタスクのものではない。**池のタスクなら
                // 自分のカーネルスタックである**（遠征スタックを持たない）。
                crate::arch::x86_64::excursion_stack_range_for(excursion_home_of(next), index)
            }
        };
        if next_sp < next_bottom || next_sp >= next_top {
            // **文言のうち `is outside its stack` と `stacks are mixed` は、
            // 判定の期待マーカーである**（`xtask` の `smp-ap-test
            // ap-forced-current-range-check`）。**深さを足すときに前者を書き換えて
            // 落とした**（実測。2026-09-14）——**検出は効いていたのに、
            // マーカーだけが外れた。** **`docs/coding-standards.md` の
            // 「期待マーカーを合わせるのを忘れると……その破壊の項目だけが落ちる」
            // の種類である。** **両方を残したまま深さを足すこと。**
            serial_line(format_args!(
                "[ERROR] task: task {next} saved_rsp {next_sp:#x} is outside its stack for \
                 excursion depth {next_depth} [{:#x}, {:#x}); stacks are mixed; halting",
                next_bottom, next_top
            ));
            common::arch::x86_64::halt_forever();
        }

        // **CR3 を入れ替える（W1-c-2。`ADR-0060`）。** **出る側を検算してから、入る側を載せる**
        // （[`swap_page_table_root_for_switch`] の doc）。**既定の起動では同じ値で、載せ替えは起きない**
        // （W1-c-4 の `concurrent-test` では載せ替える）。
        swap_page_table_root_for_switch(current, next);

        // **回復点を入れ替える（W1-b。`ADR-0060`）。**
        //
        // **`CURRENT_RECOVERY` はアセンブラが `[rip + sym]` で読むので、
        // 単一のアドレスでなければならない。** **スロットで引けない。**
        // **したがって、出る側の値を控え、入る側の値を載せる。**
        //
        // **既定の起動では同じ値を書き戻す**——**遠征中に切り替えが起きないので、
        // 両方とも 0 である。** **違う値になるのは W1-c-4 の `concurrent-test` である。**
        //
        // 破壊テスト (W1-c-4, task-switch-keep-recovery): 入れ替えない。**後から遠征へ入った側の回復点が
        // 載ったまま残り、先に入った側が終了させられると、他方の回復点へ跳ぶ。**
        #[cfg(not(feature = "task-switch-keep-recovery"))]
        {
            scheduler::set_current_recovery(
                current,
                crate::arch::x86_64::current_excursion_recovery(),
            );
            crate::arch::x86_64::set_current_excursion_recovery(scheduler::current_recovery(next));
        }
        // **載った回復点が、入るタスクのスロットの行の中に在ること（W1-c-4）。**
        //
        // **`stacks are mixed` と同じ形の検算である**（`ring3::excursion_recovery_belongs_to_slot` の doc）。
        // **入れ替えを省く破壊テストを落とすのはここである**——**例外による終了処理の側では落ちなかった。**
        // **2 本が同時に走っても、例外による終了処理が起きるのは相手が Ring 3 を出た後だったので、
        // `enter` 自身の控えと戻しが辻褄を合わせてしまった**（`ADR-0060` の W1-c-4 の Addendum）。
        let recovery = crate::arch::x86_64::current_excursion_recovery();
        if !crate::arch::x86_64::excursion_recovery_belongs_to(recovery, excursion_home_of(next)) {
            report_foreign_recovery_on_switch(next, recovery);
        }

        // **FP の状態を入れ替える（`ADR-0058` の Decision 1）。**
        //
        // **ここが「切り替えの 1 点」である。** カーネルは XMM を使わない
        // （決定 5）ので、**カーネルへ入って同じタスクへ戻るだけなら退避は
        // 要らない。** **別のタスクへ移るこの 1 点だけが要る。**
        //
        // **`spawn` はここを通らない**——同じタスクの上で入れ子になるので、
        // あちらは遠征の側で退避する（決定 2）。
        //
        // SAFETY: IF=0 かつ BKL の内側で、この配列に触るのはここだけである。
        // 添字は `current` と `next` で、どちらも `TASK_COUNT` 未満である
        // （`pick_next` と `current_index` の値域）。
        //
        // **FS と GS の基底も、同じ 1 点で入れ替える**（2026-10-05。`arch` の `UserRegisters`）。**置き場
        // （[`USER_REGISTER_AREAS`]）の中身は「ユーザーの実行の文脈が持つレジスタ」の組である。**
        unsafe {
            let areas = &mut *core::ptr::addr_of_mut!(USER_REGISTER_AREAS);
            crate::arch::x86_64::save_user_registers(&mut areas[current]);
            // 破壊テスト (W1-c-4, fp-switch-no-restore): 載せない（保存は残す）。**入ったタスクが出た側の
            // XMM の値のまま走る。**
            // 破壊テスト (2026-10-05, fs-base-switch-no-restore): FP だけを載せ、基底を載せない。**入ったタスクが、
            // 出た側の FS の基底のまま走る。**
            #[cfg(all(
                not(feature = "fp-switch-no-restore"),
                not(feature = "fs-base-switch-no-restore")
            ))]
            crate::arch::x86_64::restore_user_registers(&areas[next]);
            #[cfg(feature = "fs-base-switch-no-restore")]
            crate::arch::x86_64::restore_fp_state(areas[next].fp());
        }

        set_current_index(next);
        scheduler::add_switch();
        scheduler::add_resume(next);

        // RSP0 を次タスクのスタック頂点へ更新する（§2.2、効くのは M5-e）。
        // 破壊テストでの確認: drop-rsp0 では更新を落とす。読み戻し検査で検出される。
        //
        // **W1-b で、次のタスクの欄から取る形にした。** **かつては
        // `stack_top(next)` を書いていた**——**そのタスクが Ring 3 の遠征に
        // 入っている間は、それが誤りである**（`RSP0` は遠征スタックを指して
        // いなければならない）。
        //
        // **切り替えの側に「遠征中か」の分岐は足さない。** **値の出どころが
        // 変わるだけである**（`ADR-0060`）。
        //
        // **既定の起動では `stack_top(next)` に等しい**——**遠征中に切り替えが
        // 起きないからである**（実行可能なタスクがメインだけで、上の
        // `next == current` で早く戻る）。**等しくなくなるのは W1-c-4 の `concurrent-test` である。**
        let expected_top = scheduler::kernel_entry_stack_top(next);
        // **0 なら止める（W1-c-3c）。** **下の読み戻しは「書いた値が載ったか」を見るので、
        // 欄が 0 なら 0 と 0 を比べて通る**——**W1-b でメインのタスクの `kernel_entry_stack_top` を 0 のまま
        // 残した形を、起動ログの突き合わせだけが検出した**（`docs/verification-coverage.md`）。
        // **同じ形が、W1-c-1 で足した 1 本（`RING3_TASK`）で繰り返しうる**
        // （`docs/wayland-inventory.md` の「W1-c-4 で一斉に発火するもの」の #2）。
        if expected_top == 0 {
            report_zero_kernel_entry_stack_top_on_switch(next);
        }
        #[cfg(not(feature = "task-switch-drop-rsp0"))]
        // SAFETY: stack_top は次タスクの有効なスタック頂点。切り替えの割り込み
        // 禁止区間から呼んでいる。
        unsafe {
            crate::arch::x86_64::set_active_kernel_entry_stack_top(expected_top);
        }
        // 実際の状態を読む。RSP0 は M5-e まで挙動に現れないので、間違った値が書かれても
        // 誰も気づかない。TSS から読み戻して期待値と一致することをその場で確かめる
        // （A-1 / M5-b と同じく実状態を見る）。drop-rsp0 では更新を落としているので
        // ここで食い違い、halt する。
        let readback = active_kernel_entry_stack_top();
        if readback != expected_top {
            serial_line(format_args!(
                "[ERROR] task: TSS.RSP0 readback {readback:#x} != expected {expected_top:#x} \
                 after switch to task {next}; halting",
            ));
            common::arch::x86_64::halt_forever();
        }

        // 破壊テストでの確認 (i): 次タスクの保存コンテキストの rbx スロットを壊す。
        // 復帰した次タスクは rbx が base+1 と食い違うのを GPR 照合で検出する。
        #[cfg(feature = "task-switch-drop-reg")]
        // SAFETY: next_sp は次タスクの IrqContext 先頭。+8 は rbx のスロット。
        unsafe {
            core::ptr::write_volatile((next_sp as *mut u64).add(1), 0xDEAD_BEEF);
        }

        next_sp
    }
}

/// あるタスクが、自分以外のコアの `CURRENT` に入っているか（S4-c-3-2b）。
///
/// 第 2 層のフィルタと、二重選択の検出器が共有する述語である。
///
/// # この述語自体には `cfg` を付けない
///
/// 破壊テスト `sched-ignore-current` が無効にするのはフィルタでの参照だけで、検出器の参照は
/// 生かす。述語ごと `cfg` で消すと検出器も一緒に死に、2 層とも壊した構成で主マーカーが
/// 出なくなる。壊したい対象は「フィルタが見ること」であって「見る手段が在ること」では
/// ない。
///
/// # 限界
///
/// フィルタと検出器は同じ出所（`CURRENT`）から両辺を導くので、この述語自体の誤りは
/// 検出できない。詳細は ADR-0026 の「条件つきの安全」。
fn is_running_on_another_cpu(task: usize, cpu: usize, currents: &[usize; MAX_CPUS]) -> bool {
    currents
        .iter()
        .enumerate()
        .any(|(other, &running)| other != cpu && running == task)
}

/// 全コアの `CURRENT` を読む（S4-c-3-2b）。第 2 層と検出器の入力である。
fn current_indices() -> [usize; MAX_CPUS] {
    let mut out = [NO_CURRENT_TASK; MAX_CPUS];
    for (cpu, slot) in out.iter_mut().enumerate() {
        if let Some(current) = CURRENT.slot(cpu) {
            *slot = current.load(Ordering::Relaxed);
        }
    }
    out
}

/// 第 2 層が候補を弾いたか（S4-c-4-3）。[`pick_next`] が立て、
/// [`schedule_switch`] が 1 度だけ報告する。
static LAYER_TWO_SKIPPED: AtomicBool = AtomicBool::new(false);

/// 第 2 層が働いたことを既に報告したか。系全体で 1 度だけ出す。
static LAYER_TWO_SKIP_REPORTED: AtomicBool = AtomicBool::new(false);

/// 第 2 層が候補を弾いたことを、1 度だけ報告する（S4-c-4-3）。
///
/// # なぜ「鳴らないこと」では足りないのか
///
/// 第 2 層の実証を「二重選択の検出行が出ないこと」で行うと、系が別の理由で止まった場合と
/// 区別できない。実際、第 1 層を外した構成では `GPR_BUF` がコア間で競合し、GPR 照合が
/// 停止する（毎回起きることを実測した）。止まった後は何も起きないので、検出行が出ないのは
/// 当たり前になる。
///
/// 働いた側を直接観測すれば、この曖昧さが消える。この行が出ていれば、第 2 層は確かに
/// 候補を弾いている。
#[inline(never)]
fn report_layer_two_skip() {
    if !LAYER_TWO_SKIPPED.load(Ordering::Relaxed) {
        return;
    }
    if LAYER_TWO_SKIP_REPORTED.swap(true, Ordering::Relaxed) {
        return;
    }
    serial_line(format_args!(
        "task: the second guard layer skipped a candidate that another cpu is running"
    ));
}

/// 担当外のタスクを選んだことを既に報告したか。系全体で 1 度だけ出す。
static FOREIGN_ADOPTION_REPORTED: AtomicBool = AtomicBool::new(false);

/// 自コアが担当していないタスクを選んだことを、1 度だけ報告する（S4-c-4-2）。
///
/// # なぜ検出器と別に要るのか
///
/// 「ウィンドウがあること」を運に依らず観測するためである。二重選択の検出器は「他コアが今
/// 走らせているタスクを選んだ」ときにしか鳴らないので、第 1 層だけを外した構成
/// （第 2 層が防ぐ）では鳴らない。そこで「AP がワーカーを走らせられたのか、そもそも
/// 走らせていないのか」を区別する手段が無くなる。区別できないと、対照が「ウィンドウが無いから
/// 鳴らない」に戻る（S4-c-3-2b で実際に踏んだ形）。
///
/// # ハートビートの標本抽出に依存しない
///
/// `ap_current` は 1 秒ごとのスナップショットなので、短時間だけワーカーを走らせた場合に
/// 取り逃す。こちらは起きた瞬間に 1 度だけ行を出すので、観測が運に依存しない。
///
/// 本番では鳴らない。第 1 層が候補から外し、落ち先も定義上自コアの担当である。
/// 発火条件が無いことに意味があるので、本番ビルドに置く。
#[inline(never)]
fn report_foreign_task_adoption(next: usize, cpu: usize, owners: &[usize; TASK_COUNT]) {
    let owner = owners[next];
    if owner == cpu {
        return;
    }
    if FOREIGN_ADOPTION_REPORTED.swap(true, Ordering::Relaxed) {
        return;
    }
    serial_line(format_args!(
        "[ERROR] task: cpu {cpu} selected task {next}, which is owned by cpu {owner}; the \
         first guard layer did not keep it out"
    ));
}

/// 二重選択の検出器が既に鳴ったか。系全体で 1 度だけ出す。
static DOUBLE_SELECTION_REPORTED: AtomicBool = AtomicBool::new(false);

/// 同じタスクが 2 つのコアから選ばれたことを、1 度だけ報告する（S4-c-3-2b）。
///
/// # 本番ビルドにも在る
///
/// 発火条件が無いことに意味がある。守りが 2 層とも効いている限りここは鳴らないので、
/// 「鳴らないこと」が主張になる。そのためにはコードが在ることが要る。「本番で出ない」と
/// 「コードが無い」を区別できるように、`cargo xtask check` が既定ビルドのバイナリに
/// このシンボルが在ることを見る（`detector-symbol-present`）。
///
/// 主たる論拠は構造の側にある。破壊テスト `sched-ignore-current` が触るのは [`pick_next`] の
/// フィルタでの参照だけで、ここの呼び出しに `cfg` は付かない。よって検出器は構成に
/// よらず全ビルドに在る。シンボル検査はその裏取りである。
///
/// シンボル検査の限界も書いておく。見えるのは「呼ばれうる位置に在る」までで、
/// 「正しい位置で呼ばれる」ことは示さない。それを示すのは、2 層とも壊した構成
/// （`sched-ignore-owner` + `sched-ignore-current`）で実際に鳴ることのほうである。
#[inline(never)]
fn report_double_selection(next: usize, cpu: usize, currents: &[usize; MAX_CPUS]) {
    if !is_running_on_another_cpu(next, cpu, currents) {
        return;
    }
    if DOUBLE_SELECTION_REPORTED.swap(true, Ordering::Relaxed) {
        return;
    }
    serial_line(format_args!(
        "[ERROR] task: double selection detected: cpu {cpu} picked task {next}, which is \
         already the current task of another cpu (currents={currents:?}); both guard layers \
         were bypassed"
    ));
}

/// 次に走らせるタスクを選ぶ。ワーカーを巡回し、実行可能なものが無ければ
/// メイン（0）へ戻る。
///
/// **状態は、添字から引く関数（`state_of`）で受ける（2026-10-13）。** **以前は `[TaskState; TASK_COUNT]` を値で受けて
/// いた**——そのコピーし（1 本 72 バイト）が `schedule_switch` の枠に乗り、Ring 3 の最中のティックがこの枠を遠征スタックに
/// 載せる。池の 4 本で配列が 720 バイトになり、ティックの経路の高水位がシステムコールの経路（`bss-test` で 2914）を
/// 越えて、起動ログの高水位の行がティックの有無で揺れた（実測。値で 3312、参照で渡しても 3232）。**関数で引けば、
/// 枠に乗るのは読んだ 1 本ずつだけである。** 純粋関数のままで、ホストテストは配列を閉じ込めた閉包を渡す。
///
/// # 同じ添字を 2 度読む所が 1 つある
///
/// **以前は配列へ一度にコピーした状態で判断していたが、今は 1 本ずつ読む。** 1 回の判断の中で同じ添字を 2 度読むのは、
/// メインだけである——輪の最後で `is_runnable` を見て、落ち先で `Waiting` かを見る（今のタスクがメインのときは輪で
/// 読まないので 1 度）。ワーカーと池と足した 1 本は、それぞれ 1 度しか読まない。
///
/// **2 度読む間に、別の CPU も割り込みも状態を書かない。** 状態を書くのは、BSP のシステムコール（BKL の内側）、BSP の
/// 割り込みの入口（タイマとキーボード。BKL の内側で IF=0）、足した 1 本の終わり（`ring3_task_main`。BSP で IF=1）で、
/// ここは BSP の切り替え（IF=0）の中で走るので、同じ CPU の書き手は割り込めない。AP は、担当の違うタスクの状態を
/// 読まず（担当の判定が先で、読むのは AP 用アイドルだけ）、BSP のタスクの状態を書かない（タイマの待ちを起こすのは
/// BSP のティックだけである。`crate::interrupts` の `advance_clock`）。**これは「ユーザーのタスクはすべて BSP で走る」
/// 前提に依る**（`ADR-0085` の一覧。2026-10-13）。**書き手が別の CPU に出る段（2 CPU 以上）では、輪で読んだメインの値を
/// 落ち先の判定に使い回す形にする**——2 度読んでも、読んだ値はどれも、その時点の状態として整合はしている
/// （`Waiting` から `Ready` へ変わるだけなので、どちらを見ても選ぶ先は間違いではない）。
// no-swap の破壊テストのビルドではスイッチしないので、次タスクを選ばず未使用になる。
#[cfg_attr(feature = "task-switch-no-swap", allow(dead_code))]
fn pick_next(
    state_of: impl Fn(usize) -> TaskState,
    owners: &[usize; TASK_COUNT],
    currents: [usize; MAX_CPUS],
    cpu: usize,
    current: usize,
) -> usize {
    for offset in 1..=WORKER_COUNT {
        let cand = if current == 0 {
            ((offset - 1) % WORKER_COUNT) + 1
        } else {
            ((current - 1 + offset) % WORKER_COUNT) + 1
        };
        // 第 1 層: 自コアが担当のタスクだけを候補にする（S4-c-1）。
        //
        // 破壊テスト (sched-ignore-owner): この層だけを外す。それだけでは二重選択は起きない。
        // 第 2 層が防ぐ。第 2 層が働いていることの実証がこの破壊テストの役目である。
        #[cfg(not(feature = "sched-ignore-owner"))]
        if owners[cand] != cpu {
            continue;
        }
        // 第 2 層: 他コアが今走らせているタスクは選ばない（S4-c-3-2b）。
        //
        // 本番では発火条件が無い。担当が互いに素なので、自コア担当のタスクが他コアの
        // `CURRENT` に入ることがない。発火条件が無いことに意味があるので、本番ビルドにも
        // 置く。
        //
        // 破壊テスト (sched-ignore-current): ここの参照だけを外す。述語も検出器もそのまま残る
        // （[`is_running_on_another_cpu`] の doc）。
        #[cfg(not(feature = "sched-ignore-current"))]
        if is_running_on_another_cpu(cand, cpu, &currents) {
            // 第 2 層が実際に働いたことを記録する（S4-c-4-3）。
            //
            // ここでは行を出さない。`pick_next` は純粋関数でホストテストが直に呼ぶので、
            // シリアルへ触ると host で動かなくなる。フラグだけ立てて、行は
            // `schedule_switch` から出す。
            //
            // 「鳴らないこと」ではなく「働いたこと」を観測するために要る。競合中に別の
            // 検査が系を止めうるので、検出行が出ないことは「第 2 層が防いだ」の証明に
            // ならない（`GPR_BUF` の競合で実際に停止する）。働いた側を直接観測する。
            LAYER_TWO_SKIPPED.store(true, Ordering::Relaxed);
            continue;
        }
        if state_of(cand).is_runnable() {
            return cand;
        }
    }
    // **Ring 3 を走らせるタスクの輪（W1-c-4 の足した 1 本と、M3a の池とメイン。[`USER_RING_LEN`]）。**
    // **ワーカーの巡回より後に見る**——**デモの間は選ばれない**（デモは `init` より前に終わり、足した 1 本と
    // 池はその後に起動する）。
    //
    // **今のタスクの次から一巡し、走れる最初の者を選ぶ。** **今のタスク自身は選ばない**——走れるのが自分だけなら
    // 落ち先へ戻る（足した 1 本がメインと交互に走っていた W1-c-4 の形と同じ）。**輪なので、走れる者はどれも 1 周の
    // うちに必ず選ばれる**（2026-10-13。以前は足した 1 本 → 池 → 足した 1 本 → … と回りえた）。**メインが輪で選ばれる
    // のは `Ready` のときだけで、`Blocked` のメインへ戻るのは下の落ち先である**（デモの形。期待値は今までどおり）。
    // **2 層は同じ形で掛ける。** **担当は BSP（池は作った側）なので、AP からは選ばれない**（`ADR-0085` の決定 5）。
    // **起動直後の池は `Uninitialized` で、選ばれない。**
    let (start, count) = match user_ring_position(current) {
        Some(position) => (position + 1, USER_RING_LEN - 1),
        None => (0, USER_RING_LEN),
    };
    for offset in 0..count {
        let cand = user_ring_member((start + offset) % USER_RING_LEN);
        if owners[cand] == cpu
            && !is_running_on_another_cpu(cand, cpu, &currents)
            && state_of(cand).is_runnable()
        {
            return cand;
        }
    }
    // **既定のタスクが待っているなら、自コアのアイドルへ落ちる（W2-c-1。`ADR-0061`）。**
    //
    // **`Waiting` だけを見る。** **`Blocked` では落ちない**——**プリエンプティブデモは
    // 締切でワーカーを `Blocked` にし、メインへ戻ることで終わる。** **そこをアイドルへ
    // 変えると、デモから戻れず起動が進まない。** **`ADR-0061` の決定 3（`Waiting` を
    // `Blocked` と分ける）が効く 2 つ目の場所である。**
    //
    // **W2-c-1 では誰も `Waiting` にならないので、この分岐は通らない。** **通るのは
    // W2-c-2（`read(0)` が待つ）からである。**
    let fallback = default_task_for(cpu);
    if matches!(state_of(fallback), TaskState::Waiting(_)) {
        return idle_task_for(cpu);
    }

    // 実行可能な担当ワーカーが無いので、自コアの既定タスクへ落ちる（S4-c-3-1）。
    // 固定の `0` から変えた理由は [`default_task_for`] の doc。
    //
    // bootstrap processor から見た振る舞いは変わらない（`default_task_for(0)` は
    // `MAIN_TASK` = 0）。既存の表明の期待値は 1 つも動いていない。
    default_task_for(cpu)
}

/// ワーカー本体（`global_asm!`）から呼ばれる。現タスクの GPR 基準値を返す。
pub(crate) extern "sysv64" fn current_task_base() -> u64 {
    scheduler::base(current_index())
}

/// ワーカー本体から呼ばれる。往復後の 15 本の GPR（`GPR_BUF`）を基準値と照合し、
/// 結果を出す。残りラウンドがあれば 1、無ければ 0 を返す。
pub(crate) extern "sysv64" fn verify_gprs_and_advance() -> u64 {
    let current = current_index();
    let base = scheduler::base(current);

    // SAFETY: ワーカー本体が直前に 15 本を書き込んだ共有バッファ。
    let buf = unsafe { *addr_of!(GPR_BUF) };
    let mut mismatches = 0u32;
    let mut first_bad = None;
    for (i, &tag) in GPR_TAGS.iter().enumerate() {
        let expected = base.wrapping_add(tag);
        if buf[i] != expected {
            mismatches += 1;
            if first_bad.is_none() {
                first_bad = Some((tag, buf[i], expected));
            }
        }
    }

    let remaining = scheduler::rounds_left(current).saturating_sub(1);
    scheduler::set_rounds_left(current, remaining);
    let round = ROUNDS_PER_WORKER - remaining;
    let name = if current == 1 { 'A' } else { 'B' };

    if mismatches == 0 {
        serial_line(format_args!(
            "task: {name} round {round}/{ROUNDS_PER_WORKER}: all 15 GPRs survived the switch \
             (base={base:#x})"
        ));
    } else {
        let (tag, got, exp) = first_bad.unwrap();
        serial_line(format_args!(
            "[ERROR] task: {name} round {round}: {mismatches} GPR(s) corrupted across the switch; \
             tag {tag} got {got:#x} expected {exp:#x}; halting"
        ));
        common::arch::x86_64::halt_forever();
    }

    if remaining == 0 {
        0
    } else {
        1
    }
}

/// ワーカー本体から、全ラウンドを終えたときに呼ばれる。現タスクを終了扱いに
/// して yield する。以後スケジューラはこのタスクを選ばない。
pub(crate) extern "sysv64" fn worker_done_and_yield() {
    let current = current_index();
    scheduler::set_state(current, TaskState::Finished);
    let name = if current == 1 { 'A' } else { 'B' };
    serial_line(format_args!(
        "task: {name} finished all rounds; yielding for good"
    ));
    yield_now();
}

// ============================================================================
// M5-d: プリエンプティブ化（タイマからのスケジューリング）
// ============================================================================

/// プリエンプティブデモを実行するティック数（100Hz なので 200 ≒ 2 秒）。
const PREEMPTIVE_DEMO_TICKS: u64 = 200;

extern "C" {
    /// プリエンプティブなワーカー本体（`global_asm!`）。yield を呼ばず、GPR に
    /// pattern を保持しながらビジーループする。timer が切り替える。
    static zeikos_preemptive_body: u8;
}

/// プリエンプティブデモを実行し、検証する（M5-d）。
///
/// timer が動いている状態（sti 済み）で呼ぶこと。2 本のビジーループワーカーを
/// 起動し、初回スイッチ（yield）でワーカーへ入る。以後 timer がワーカー間を
/// プリエンプトで回す。締切に達すると [`on_timer_tick`] がワーカーを実行不可に
/// してメインへ戻し、この関数が会計・進捗・レジスタ照合・ウィンドウカウントを検査して
/// 戻る。
pub fn run_preemptive_demo() {
    require_bootstrap_processor("the preemptive demo");
    // SAFETY: run_timer_loop の sti 直後、起動時の単一実行文脈から 1 回だけ
    // 呼ばれる。スケジューラは M5-c のデモが終わった状態。
    unsafe {
        setup_preemptive_tasks();
    }

    serial_line(format_args!(
        "task: starting preemptive demo with {WORKER_COUNT} busy-loop workers for \
         {PREEMPTIVE_DEMO_TICKS} ticks"
    ));

    // 初回スイッチ。メインがワーカー A へ入る。以後 timer がプリエンプトする。
    // 締切で on_timer_tick がここへ戻す。
    yield_now();

    // --- 会計・進捗・ウィンドウカウントを閉じる ---
    // ワーカーは実行不可だがタイマは動き続けているので、`switches` と
    // `resumes` は IF=0 の経路が加算しうる。フィールド単位の volatile な
    // 読みで取る（S0-b。`scheduler` の表を参照）。
    let switches = scheduler::switches();
    let resume_sum: u64 = (0..TASK_COUNT).map(scheduler::resumes).sum();
    let a_iters = scheduler::iterations(1);
    let b_iters = scheduler::iterations(2);
    let window_preempts = PREEMPT_IN_WINDOW.load(Ordering::Relaxed);

    serial_line(format_args!(
        "task: preemptive demo finished. switches={switches}, sum(resumes)={resume_sum}, \
         A iterations={a_iters}, B iterations={b_iters}, \
         preempts in the GPR window={window_preempts}"
    ));

    // 進捗: 両ワーカーが何度も回った。
    let progress = a_iters > 0 && b_iters > 0;
    // 会計: 各スイッチが 1 タスクを再開したので合計が一致する（非決定的順序でも）。
    let accounting = switches == resume_sum;
    // 統計的レジスタ検証が実際にウィンドウを捉えたこと（条件1）。捉えていなければ、
    // レジスタ照合は何も検証していない。
    let window_meaningful = window_preempts > 0;

    if !progress {
        serial_line(format_args!(
            "[ERROR] task: a worker made no progress (A={a_iters}, B={b_iters}); the timer did \
             not preempt fairly; halting"
        ));
        common::arch::x86_64::halt_forever();
    }
    if !accounting {
        serial_line(format_args!(
            "[ERROR] task: preemptive accounting did not balance (switches != sum(resumes)); halting"
        ));
        common::arch::x86_64::halt_forever();
    }
    if !window_meaningful {
        serial_line(format_args!(
            "[ERROR] task: no preemption landed in the GPR window; the register check verified \
             nothing (widen the window or run longer); halting"
        ));
        common::arch::x86_64::halt_forever();
    }

    serial_line(format_args!(
        "task: preemptive switch verified (progress, accounting, and {window_preempts} \
         register round-trips through preemption all held)"
    ));
}

/// プリエンプティブデモ用にスケジューラを組み直し、2 本のビジーループワーカーを
/// 起動する。
///
/// # Safety
///
/// timer が動いている状態で、起動時の単一実行文脈から 1 回だけ呼ぶこと。M5-c の
/// デモが終わっていること（ワーカースタックのガードページは M5-c で設置済み。
/// ここでは再設置しない）。
unsafe fn setup_preemptive_tasks() {
    let entry = addr_of!(zeikos_preemptive_body) as u64;
    let main_top = crate::arch::x86_64::kernel_stack_range().top.as_u64();

    // SAFETY: 単一実行文脈。timer は IF=1 だが、この関数は yield する前に
    // 走り、スケジューラの current はメイン（0）のままである。ここでの更新中に
    // プリエンプトが起きても、current=メインで実行可能なワーカーがまだ無い間は
    // pick_next がメインを返すので no-op になる（順序の安全性は最初のワーカーを
    // 実行可能にした後に yield で入ることに依存する）。
    let _guard = common::critical::InterruptGuard::enter();
    set_current_index(0);
    scheduler::set_switches(0);
    scheduler::init_task(
        0,
        Task {
            stack_top: main_top,
            stack_bottom: crate::arch::x86_64::kernel_stack_range().bottom.as_u64(),
            // **メインのタスクの RSP0 を埋める（W1-c-3c で見つけた）。** **ここは `EMPTY_TASK` の
            // 0 のままで、デモの締切でメインへ戻る切り替えが TSS.RSP0 へ 0 を書いていた。**
            // **`setup_tasks` は W1-b で同じ欄を埋めた**（あちらの注記）**が、この再初期化で
            // 0 に戻っていた。** **読み戻しは 0 と 0 を比べて通り、`init` が最初の遠征の戻り先
            // として TSS から 0 を読んでいた。** **W1-c-3c の「0 なら止める」が起動の中で検出した。**
            kernel_entry_stack_top: main_top,
            state: TaskState::Blocked,
            ..EMPTY_TASK
        },
    );
    for w in 0..WORKER_COUNT {
        let (guard, top) = worker_stack_bounds(w);
        // ガードページは M5-c で設置済み。ここでは偽コンテキストだけ作り直す。
        // SAFETY: top はガードページ済みのワーカースタックの頂点。M5-c のデモは
        // 終わっており、このスタックは今は誰も使っていない。
        let saved_stack_pointer = unsafe { build_initial_context(top, entry) };
        let base = 0xA1A1_0000u64 + (w as u64) * 0x1111_0000;
        scheduler::init_task(
            1 + w,
            Task {
                saved_stack_pointer,
                stack_top: top.as_u64(),
                stack_bottom: guard.as_u64() + GUARD_SIZE as u64,
                kernel_entry_stack_top: top.as_u64(),
                excursion_depth: 0,
                page_table_root: 0,
                current_recovery: 0,
                state: TaskState::Ready,
                // BSP のワーカーである。`GPR_BUF` に触るので AP へ渡さない
                // （ADR-0023 Addendum §5。タスクのコア間移動を実装しない）。
                owner: common::percpu::BOOTSTRAP_PROCESSOR_SLOT,
                ring3_slot: 0,
                base,
                rounds_left: 0,
                iterations: 0,
                resumes: 0,
            },
        );
    }
    scheduler::set_demo_active(true);
    scheduler::set_demo_deadline(timer_ticks() + PREEMPTIVE_DEMO_TICKS);
    PREEMPT_IN_WINDOW.store(0, Ordering::Relaxed);
    // _guard の drop でここを抜けると割り込みが復元される（元が IF=1 なら sti）。
}

/// プリエンプティブなワーカー本体から呼ばれる。往復（プリエンプト）後の 15 本の
/// GPR（`GPR_BUF`）を基準値と照合し、進捗カウンタを増やす。
pub(crate) extern "sysv64" fn verify_preemptive_gprs() {
    let current = current_index();
    let base = scheduler::base(current);

    // SAFETY: ワーカー本体が直前に 15 本を書き込んだ共有バッファ。
    let buf = unsafe { *addr_of!(GPR_BUF) };
    for (i, &tag) in GPR_TAGS.iter().enumerate() {
        if buf[i] != base.wrapping_add(tag) {
            let name = if current == 1 { 'A' } else { 'B' };
            serial_line(format_args!(
                "[ERROR] task: {name} GPR tag {tag} corrupted across a preemptive switch; \
                 got {:#x} expected {:#x}; halting",
                buf[i],
                base.wrapping_add(tag)
            ));
            common::arch::x86_64::halt_forever();
        }
    }
    scheduler::add_iteration(current);
}

/// プリエンプティブなワーカー本体のループ先頭から呼ばれる。現タスクの base を
/// 返す。IF=1 の地点である。
///
/// preempt-in-critical の破壊テストでの確認では、ここで共有ロックを保持したまま少し
/// スピンする。破壊テストのビルドでは InterruptGuard が cli を落とすので、保持中も IF=1 の
/// ままになり、timer がプリエンプトして別ワーカーが同じロックを取ろうとし、
/// 二重取得検出が発火する。正常ビルドではこの経路は cfg で消える。
pub(crate) extern "sysv64" fn preemptive_loop_top() -> u64 {
    #[cfg(feature = "task-preempt-in-critical")]
    {
        // サボタージュをこの保持ウィンドウの間だけ arm する（Drop で disarm）。arm 中だけ
        // Locked の cli が省かれ、on_timer_tick の防御スキップが bypass される。arm ウィンドウの
        // 外＝デモ開始は正常な cli の下で走るので startup レースが起きない（かつては
        // 大域的に壊していた。verification-coverage 参照）。
        let _armed = common::critical::arm_sabotage();
        let mut held = DEMO_LOCK.lock();
        let current = current_index();
        *held = current as u64;
        // timer ティックが 1 つ跨ぐ程度スピンして、保持中のプリエンプトを誘う。arm 中
        // なので IF=1 のままで、このウィンドウで timer が食い込み、別ワーカーが同じ DEMO_LOCK を
        // 取って二重取得検出が発火する。
        for _ in 0..2_000_000u64 {
            core::hint::spin_loop();
        }
        // 明示的にロックを解放してから、_armed が block 末で drop されて disarm する
        // （宣言の逆順なので必ずロック解放の後に disarm）。
        drop(held);
    }
    current_task_base()
}

#[cfg(test)]
mod tests {
    use super::{
        TaskState, AP_IDLE_TASK, TASK_COUNT, THREAD_TASKS, THREAD_TASK_FIRST, WORKER_COUNT,
    };

    /// 全タスクを bootstrap processor 担当に置いた構成。
    ///
    /// # S4-c-2 以降、これは本番の実態ではない
    ///
    /// S4-c-1 の時点では全タスクが bootstrap processor 担当だったので、
    /// これは実態そのものだった。S4-c-2 で AP 用アイドルタスク（添字
    /// [`AP_IDLE_TASK`]）の担当が AP になったので、その一致は失われている。
    /// 本番では起こらない構成になったということである。
    ///
    /// それでも残す。下の [`pick_next`] を通る既存の表明は「担当が全部
    /// 自コアなら、担当コアを入れる前と同じに振る舞う」ことを示しており、
    /// その主張自体は本番と一致するかどうかに依らない。ただし
    /// 一致していると読まれると困るので、一致が切れたことを書いておく。
    const ALL_BSP: [usize; TASK_COUNT] = [common::percpu::BOOTSTRAP_PROCESSOR_SLOT; TASK_COUNT];

    /// どのコアも何も走らせていない `CURRENT`（S4-c-3-2b）。
    ///
    /// 第 2 層が何も弾かない入力である。既存の表明はすべてこれを通すので、
    /// 第 2 層を足しても期待値が 1 つも動かない。
    const NOBODY_RUNNING: [usize; common::percpu::MAX_CPUS] =
        [super::NO_CURRENT_TASK; common::percpu::MAX_CPUS];

    /// 第 2 層の述語は、自コアを数えない（S4-c-3-2b）。
    ///
    /// 自分の `CURRENT` に入っているのは当たり前なので、そこで弾くと
    /// 現タスクを選び直せなくなる（`pick_next` が現タスクを返しうるという
    /// 既存の契約が壊れる）。
    #[test]
    fn the_layer_two_predicate_ignores_the_calling_cpu() {
        let mut currents = NOBODY_RUNNING;
        currents[0] = 1;
        // bootstrap processor 自身がタスク 1 を走らせている。自分は数えない。
        assert!(!super::is_running_on_another_cpu(1, 0, &currents));
        // AP から見ると、タスク 1 は他コアが走らせている。
        assert!(super::is_running_on_another_cpu(1, 1, &currents));
        // 誰も走らせていないタスクは、どちらから見ても弾かれない。
        assert!(!super::is_running_on_another_cpu(2, 0, &currents));
        assert!(!super::is_running_on_another_cpu(2, 1, &currents));
    }

    /// sentinel は「走っている」に数えない（S4-c-3-2b）。
    ///
    /// sentinel は `usize::MAX` で、どのタスクの添字とも一致しない。
    /// 一致してしまうと、まだ何も割り当てていないコアが、全タスクを
    /// 「他コアが走らせている」ことにしてしまう。
    #[test]
    fn the_sentinel_is_not_treated_as_a_running_task() {
        for task in 0..TASK_COUNT {
            assert!(!super::is_running_on_another_cpu(task, 0, &NOBODY_RUNNING));
        }
    }

    /// 第 2 層は、他コアが走らせているタスクを候補から外す（S4-c-3-2b）。
    ///
    /// 本番では発火条件が無い（担当が互いに素）ので、担当を意図的に
    /// そろえて第 2 層だけを働かせる。`sched-ignore-owner` を入れた構成が
    /// これにあたる。
    #[test]
    fn layer_two_skips_a_task_that_another_cpu_is_running() {
        let all_ready = states([true, true, true, true, true, true]);
        // 全部 bootstrap processor 担当（= 第 1 層が何も弾かない構成）。
        let mut currents = NOBODY_RUNNING;

        // AP がワーカー 1 を走らせている。bootstrap processor はワーカー 2 を選ぶ。
        currents[1] = 1;
        assert_eq!(
            super::pick_next(|task| all_ready[task], &ALL_BSP, currents, 0, 0),
            2
        );

        // AP がワーカー 2 を走らせている。bootstrap processor はワーカー 1 を選ぶ。
        currents[1] = 2;
        assert_eq!(
            super::pick_next(|task| all_ready[task], &ALL_BSP, currents, 0, 0),
            1
        );

        // `MAX_CPUS = 2` では、塞がるワーカーは同時に 1 本までである。
        // 他コアは 1 つで、1 コアは 1 タスクしか走らせないためで、
        // 「2 本とも塞がって落ち先へ行く」は現在の構成では作れない。
        // `MAX_CPUS` を上げたらここに 1 件足せる。
    }

    /// 担当コアを既定（全部 BSP）にして bootstrap processor から呼ぶ短縮。
    ///
    /// 既存の契約を書き換えないための薄い包みである。S4-c-1 は振る舞い
    /// 不変の段階なので、既存の表明はそのまま残し、担当コアつきの表明を足す。
    ///
    /// # この包みを通る表明が拘束する範囲は狭い
    ///
    /// 包みは担当を全部 bootstrap processor に、呼び出しコアを bootstrap
    /// processor に固定する。したがってこれらの表明が拘束するのは
    /// 「全タスクが BSP 担当で、BSP から呼んだとき」の契約だけである。
    ///
    /// S4-c-2 以降、この固定は本番の担当割りとも一致しない（[`ALL_BSP`] の
    /// doc）。「包みを通る表明が緑」から本番について言えることは、さらに狭まった。
    ///
    /// 担当が混ざる場合や AP から呼ぶ場合は覆っていない。そちらは
    /// `super::pick_next` を直に呼ぶ表明（`a_task_owned_by_another_cpu_is_not_a_candidate`
    /// と `only_the_tasks_owned_by_this_cpu_are_rotated`）が別に持つ。
    /// 包みを通る表明がすべて通っても、担当コアの振る舞いは何も言えない。
    fn pick_next(states: [TaskState; TASK_COUNT], current: usize) -> usize {
        super::pick_next(
            |task| states[task],
            &ALL_BSP,
            NOBODY_RUNNING,
            common::percpu::BOOTSTRAP_PROCESSOR_SLOT,
            current,
        )
    }

    /// 本番の担当割り（S4-c-2 以降）。メイン + ワーカーが BSP、AP 用アイドルが AP。
    ///
    /// [`ALL_BSP`] と違い、これは本番と一致する。下の 2 本はこちらを使う。
    const PRODUCTION_OWNERS: [usize; TASK_COUNT] = {
        let mut owners = [common::percpu::BOOTSTRAP_PROCESSOR_SLOT; TASK_COUNT];
        owners[AP_IDLE_TASK] = super::AP_IDLE_TASK_OWNER;
        owners
    };

    /// どのコアの落ち先も、そのコアが担当しているタスクである（S4-c-3-1）。
    ///
    /// これが `default_task_for` の存在理由そのものである。固定の `0` だと
    /// AP の落ち先が他コアの担当になり、しかもその経路は第 1 層も第 2 層も
    /// 通らないので、検出器も鳴らずに静かに壊れる。
    ///
    /// # `MAX_CPUS` を上げるとこの表明は落ちる。それが正しい
    ///
    /// `0..MAX_CPUS` を回しているので、`MAX_CPUS` を 3 以上にした瞬間に
    /// ここが落ちる。`default_task_for` は AP をコアで区別しておらず、
    /// 2 つ目以降の AP も `AP_IDLE_TASK` へ落ちるためである（同じタスク =
    /// 同じスタックなので、複数コアが同一スタックを走る）。
    ///
    /// 落ちるのは退行ではなく、この表明が仕事をしたということである。
    /// 通すために表明のほうを弱めないこと——`0..MAX_CPUS` を
    /// `0..2` に狭めたり、AP 側を除外したりすると、危険がそのまま残って
    /// 検査だけがすべて通る。正しい直し方は
    /// コアごとにアイドルタスクを持たせることで、それは `MAX_CPUS` を
    /// 上げる作業に含まれる（`docs/deferred-decisions.md` の当該項目）。
    #[test]
    fn the_fallback_of_every_core_is_a_task_that_core_owns() {
        for cpu in 0..common::percpu::MAX_CPUS {
            let fallback = super::default_task_for(cpu);
            assert_eq!(
                PRODUCTION_OWNERS[fallback], cpu,
                "cpu {cpu} falls back to task {fallback}, which it does not own"
            );
        }
    }

    /// AP は自分のアイドルタスクへ落ちる。メインへは落ちない（S4-c-3-1）。
    ///
    /// 実行可能な担当ワーカーが無い AP を `pick_next` に通す。`MAIN_TASK` が
    /// 返ったら、AP が bootstrap processor のタスクを走らせることになる。
    #[test]
    fn an_application_processor_falls_back_to_its_own_idle_task() {
        let all_ready = states([true, true, true, true, true, true]);
        let ap = super::AP_IDLE_TASK_OWNER;
        // ワーカーは 2 本とも BSP 担当なので、AP から見た候補は 0 本である。
        assert_eq!(
            super::pick_next(
                |task| all_ready[task],
                &PRODUCTION_OWNERS,
                NOBODY_RUNNING,
                ap,
                0
            ),
            AP_IDLE_TASK
        );
        assert_eq!(
            super::pick_next(
                |task| all_ready[task],
                &PRODUCTION_OWNERS,
                NOBODY_RUNNING,
                ap,
                AP_IDLE_TASK
            ),
            AP_IDLE_TASK
        );
        // ワーカーが全部実行不可でも同じ落ち先である。
        // **足した 1 本は `Blocked` にする（W1-c-4 で引き直した）**——**`Ready` だと BSP 側がそれを選ぶ。**
        let none_ready = states([false, false, false, true, false, true]);
        assert_eq!(
            super::pick_next(
                |task| none_ready[task],
                &PRODUCTION_OWNERS,
                NOBODY_RUNNING,
                ap,
                0
            ),
            AP_IDLE_TASK
        );
        // bootstrap processor 側は従来どおりメインへ落ちる。
        assert_eq!(
            super::pick_next(
                |task| none_ready[task],
                &PRODUCTION_OWNERS,
                NOBODY_RUNNING,
                0,
                0
            ),
            super::MAIN_TASK
        );
    }

    /// 表示を変えても表現は変わらない（S4-c-2）。
    ///
    /// sentinel は `usize::MAX` のままで、出し方だけが `none` になる。
    /// この 2 つが一緒に動いてしまうと、`CURRENT` を読む側の契約が変わる。
    #[test]
    fn the_sentinel_is_displayed_as_a_word_but_still_stored_as_usize_max() {
        use super::{ApCurrent, NO_CURRENT_TASK, NO_CURRENT_TASK_DISPLAY};

        assert_eq!(NO_CURRENT_TASK, usize::MAX);
        assert_eq!(
            format!("{}", ApCurrent(NO_CURRENT_TASK)),
            NO_CURRENT_TASK_DISPLAY
        );
        // sentinel 以外は添字がそのまま出る。`none` に丸めない。
        assert_eq!(format!("{}", ApCurrent(AP_IDLE_TASK)), "3");
        assert_eq!(format!("{}", ApCurrent(0)), "0");
    }

    /// 担当コアが違うタスクは候補にならない（S4-c-1）。
    ///
    /// 第 1 層そのものの表明である。全員実行可能でも、担当が別コアなら
    /// 選ばれず、実行可能な担当が無いときの既存の経路（タスク 0）へ落ちる。
    #[test]
    fn a_task_owned_by_another_cpu_is_not_a_candidate() {
        let all_ready = states([true, true, true, true, true, true]);
        // 全部 AP 担当にすると、bootstrap processor から見て候補が無い。
        let all_ap = [1usize; TASK_COUNT];
        assert_eq!(
            super::pick_next(|task| all_ready[task], &all_ap, NOBODY_RUNNING, 0, 0),
            0
        );
        assert_eq!(
            super::pick_next(|task| all_ready[task], &all_ap, NOBODY_RUNNING, 0, 1),
            0
        );
        // 逆に、AP から見れば選べる。
        assert_eq!(
            super::pick_next(|task| all_ready[task], &all_ap, NOBODY_RUNNING, 1, 0),
            1
        );
    }

    /// 担当が混ざっていても、自コアのぶんだけを回す（S4-c-1）。
    #[test]
    fn only_the_tasks_owned_by_this_cpu_are_rotated() {
        let all_ready = states([true, true, true, true, true, true]);
        // ワーカー 1 = BSP、ワーカー 2 = AP。
        // W1-c-1 で足した末尾の 1 本は BSP 担当（本番の既定と同じ）。
        // **末尾は BSP 用アイドルで、担当は BSP である（W2-a で足した）。**
        // **期待値は動かない**——**あれは巡回の候補でも落ち先でもない。**
        // **M3a の池（末尾の 4 本）は BSP 担当で、`Uninitialized` なので選ばれない。**
        let mut mixed = ALL_BSP;
        mixed[2] = 1;
        mixed[3] = 1;
        // BSP はワーカー 1 しか選べない。現タスクが 1 でも 1 を返す
        // （`pick_next` は現タスクを返しうるという既存の契約）。
        assert_eq!(
            super::pick_next(|task| all_ready[task], &mixed, NOBODY_RUNNING, 0, 0),
            1
        );
        assert_eq!(
            super::pick_next(|task| all_ready[task], &mixed, NOBODY_RUNNING, 0, 1),
            1
        );
        // AP はワーカー 2 しか選べない。
        assert_eq!(
            super::pick_next(|task| all_ready[task], &mixed, NOBODY_RUNNING, 1, 0),
            2
        );
    }

    /// 旧 `runnable: bool` に対応する短縮。`true` = 実行可能。
    ///
    /// # S4-c-2 で入力が 1 要素増えた
    ///
    /// `TASK_COUNT` が 3 から 4 へ増えたので、既存の表明の入力も 1 つ伸びた。
    /// 足した要素は AP 用アイドルタスクで、値は本番と同じ `Ready` にしてある。
    /// `pick_next` はワーカー（`1..=WORKER_COUNT`）しか候補にしないので結果は
    /// 変わらないが、既存の表明はすべて「AP 用アイドルタスクが選ばれないこと」も
    /// 同時に主張するようになった。入力が変わったことを書いておく。
    ///
    /// # W1-c-1 でもう 1 要素増えた
    ///
    /// **足したのは Ring 3 を同時に走らせる 1 本で、値は `Ready` にしてある**
    /// （本番では `Uninitialized` だが、`Ready` のほうが強い入力である）。
    /// **既存の表明はすべて「その 1 本が選ばれないこと」も同時に主張する。**
    /// **W1-c-4 でそれを候補に加えると、この前提が崩れる**——**そのときは期待値を引き直すこと。**
    ///
    /// **W1-c-4 で引き直した。** **落ち先（メイン）を期待する 2 本だけが崩れたので、その 2 本の入力で
    /// 足した 1 本を `Blocked` にした。** **足した 1 本が選ばれる形は、下の W1-c-4 の表明が別に持つ。**
    ///
    /// **W2-a でもう 1 要素増えた（末尾）。** **BSP 用アイドルタスクで、値は本番と同じ `Ready` である。**
    /// **既存の期待値は 1 つも動いていない**——**`pick_next` の巡回にも落ち先にも入っていないので、
    /// `Ready` にしても選ばれない。** **それを主張するのが
    /// `the_bsp_idle_task_is_never_rotated_and_is_not_the_fallback` である。**
    ///
    /// **M3a でスレッドのタスクの池（4 本）が末尾へ増えた。** **入力は池の前まで（[`THREAD_TASK_FIRST`] 本）で、
    /// 池は本番の起動直後と同じ `Uninitialized` で埋める。** **既存の期待値は 1 つも動いていない**——**池が
    /// `Uninitialized` なら選ばれないことを、既存の表明が同時に主張するようになった。** **池が選ばれる形は、
    /// `a_ready_thread_task_is_chosen_and_the_pool_rotates` が別に持つ。**
    fn states(flags: [bool; THREAD_TASK_FIRST]) -> [TaskState; TASK_COUNT] {
        let mut out = [TaskState::Uninitialized; TASK_COUNT];
        for (slot, flag) in out.iter_mut().zip(flags) {
            *slot = if flag {
                TaskState::Ready
            } else {
                TaskState::Blocked
            };
        }
        out
    }

    /// この表が前提にしている形。崩れたら下の期待値を引き直すこと。
    ///
    /// # S4-c-2 で実際に崩れ、この表明が止めた
    ///
    /// `TASK_COUNT` を 3 から 4 へ増やしたとき（AP 用アイドルタスクの新設）、
    /// この表明が落ちて期待値の引き直しを促した。引き直した内容は
    /// [`states`] の doc に書いてある（入力に 1 要素増え、値は本番と同じ `Ready`）。
    /// 「崩れたら引き直せ」と書いておいた表明が、実際にその役目を果たした。
    #[test]
    fn the_demo_has_two_workers_and_one_main() {
        assert_eq!(WORKER_COUNT, 2);
        // メイン（0）+ ワーカー 2 + AP 用アイドル 1 + Ring 3 を同時に走らせる 1 本（W1-c-1）
        // + BSP 用アイドル 1（W2-a）+ スレッドのタスクの池 4（M3a）+ 切り離しの 2 本目と 3 本目（2026-12-01。スロットを 4 に
        // した。池の後ろ）。
        assert_eq!(TASK_COUNT, 12);
        assert_eq!(THREAD_TASKS, 4);
        // **足した 1 本（Ring 3）の添字は 4 で固定してある（W2-a）。** **`TASK_COUNT` から
        // 導くのをやめた**——**増やすと動き、判定が読む行の文言（`task 4 = `）が別の
        // タスクを指す。**
        assert_eq!(super::RING3_TASK, 4);
        assert_eq!(super::RING3_TASK, WORKER_COUNT + 2);
        // **BSP 用アイドルは足した 1 本の次で、池の直前である**（W2-a では末尾だった。M3a で池を後ろへ足した）。
        assert_eq!(super::BSP_IDLE_TASK, super::RING3_TASK + 1);
        assert_eq!(super::BSP_IDLE_TASK, 5);
        assert_eq!(super::BSP_IDLE_TASK, THREAD_TASK_FIRST - 1);
        assert_ne!(super::BSP_IDLE_TASK, AP_IDLE_TASK);
        // **池の後ろに、切り離しの 2 本目から後が続く**（2026-12-01。以前は池が末尾まで続いた）。
        assert_eq!(
            THREAD_TASK_FIRST + THREAD_TASKS + super::DETACHED_TASKS - 1,
            TASK_COUNT
        );
        assert!(super::is_thread_task(THREAD_TASK_FIRST));
        assert!(super::is_thread_task(THREAD_TASK_FIRST + THREAD_TASKS - 1));
        assert!(!super::is_thread_task(TASK_COUNT - 1));
        assert!(!super::is_thread_task(super::BSP_IDLE_TASK));
        // **足した 1 本は AP 用アイドルの後ろに置く。既存の添字は動かない**
        // （起動ログの `registered the AP idle task as index 3` もそのまま）。
        // **W2-a で BSP 用アイドルが付いたので、差は 2 である**（M3a の池はその後ろ）。
        assert_eq!(super::BSP_IDLE_TASK, AP_IDLE_TASK + 2);
        // AP 用アイドルはワーカーの後ろに置く。`pick_next` の走査範囲
        // （`1..=WORKER_COUNT`）の外であることが、選ばれない理由である。
        assert_eq!(AP_IDLE_TASK, WORKER_COUNT + 1);
        assert!(AP_IDLE_TASK > WORKER_COUNT);
    }

    #[test]
    fn main_is_chosen_when_no_worker_can_run() {
        assert_eq!(
            pick_next(states([false, false, false, true, false, true]), 0),
            0
        );
        assert_eq!(
            pick_next(states([false, false, false, true, false, true]), 1),
            0
        );
        assert_eq!(
            pick_next(states([false, false, false, true, false, true]), 2),
            0
        );
    }

    /// タスク 0（メイン）は、ワーカーの巡回の候補にはならない。**M3a からは Ring 3 の輪の最後に入り、`Ready` なら
    /// 輪で選ばれる**（2026-10-13）——**ワーカーが走れる間はワーカーが先で、誰も走れなければ落ち先として選ばれる
    /// ので、期待値は変わらない。**
    #[test]
    fn main_is_never_picked_as_a_rotation_candidate() {
        // メインだけが実行可能なら、返るのは 0（輪の最後。輪に入る前は落ち先の経路だった）。
        assert_eq!(
            pick_next(states([true, false, false, true, false, true]), 1),
            0
        );
    }

    /// 足した 1 本が走れるなら、メインと交互に選ばれる（W1-c-4）。
    ///
    /// **今のタスクがそれでなければ選び、それなら落ち先（メイン）へ戻す。**
    #[test]
    fn the_ring3_task_alternates_with_main() {
        let ring3_ready = states([false, false, false, true, true, true]);
        assert_eq!(pick_next(ring3_ready, 0), super::RING3_TASK);
        assert_eq!(pick_next(ring3_ready, super::RING3_TASK), 0);
    }

    /// ワーカーが走れる間は、足した 1 本より先にワーカーを選ぶ（W1-c-4）。
    #[test]
    fn workers_come_before_the_ring3_task() {
        let all_ready = states([false, true, true, true, true, true]);
        assert_eq!(pick_next(all_ready, 0), 1);
        assert_eq!(pick_next(all_ready, 1), 2);
        assert_eq!(pick_next(all_ready, super::RING3_TASK), 1);
    }

    /// `Ready` でない足した 1 本は選ばれない（W1-c-4）。
    #[test]
    fn the_ring3_task_is_not_chosen_unless_ready() {
        for state in [
            TaskState::Uninitialized,
            TaskState::Blocked,
            TaskState::Finished,
        ] {
            let mut input = states([false, false, false, true, false, true]);
            input[super::RING3_TASK] = state;
            assert_eq!(pick_next(input, 0), 0, "{state:?}");
        }
    }

    /// 既定のタスクが待っているときだけ、アイドルへ落ちる（W2-c-1）。
    ///
    /// **`Blocked` では落ちない**——**デモは締切でワーカーを `Blocked` にし、メインへ
    /// 戻ることで終わる**（`ADR-0061` の決定 3 が効く 2 つ目の場所）。
    #[test]
    fn the_fallback_goes_to_idle_only_when_the_default_task_is_waiting() {
        // メインが `Blocked`（デモの形）——落ち先はメインのままである。
        let blocked = states([false, false, false, true, false, true]);
        assert_eq!(pick_next(blocked, 0), super::MAIN_TASK);
        assert_eq!(pick_next(blocked, 1), super::MAIN_TASK);

        // メインが `Waiting`——アイドルへ落ちる。
        let mut waiting = blocked;
        waiting[super::MAIN_TASK] =
            TaskState::Waiting(super::WaitSet::single(super::Wait::Keyboard));
        assert_eq!(pick_next(waiting, 0), super::BSP_IDLE_TASK);
        assert_eq!(pick_next(waiting, 1), super::BSP_IDLE_TASK);

        // **走れるワーカーが在れば、そちらが先である**（落ち先まで来ない）。
        let mut waiting_with_worker = waiting;
        waiting_with_worker[1] = TaskState::Ready;
        assert_eq!(pick_next(waiting_with_worker, 0), 1);

        // AP は自分のアイドルへ落ちる（担当が違うので、BSP のアイドルへは行かない）。
        assert_eq!(
            super::pick_next(
                |task| waiting[task],
                &PRODUCTION_OWNERS,
                NOBODY_RUNNING,
                1,
                AP_IDLE_TASK
            ),
            AP_IDLE_TASK
        );
    }

    /// BSP 用アイドルは巡回されず、落ち先でもない（W2-a）。
    ///
    /// **これが W2-a の「振る舞いを変えていない」の主張である。** **登録して `Ready` にしても、
    /// `pick_next` の巡回範囲（`1..=WORKER_COUNT` と [`super::RING3_TASK`]）に入っておらず、
    /// 落ち先は [`super::default_task_for`] が返すメインである。**
    /// **選ぶようにするのは W2-c で、待つ者が出てからである**（`ADR-0061`）。
    #[test]
    fn the_bsp_idle_task_is_never_rotated_and_is_not_the_fallback() {
        let all_ready = states([true, true, true, true, true, true]);
        // 巡回の候補にならない（ワーカーが走れるときも、走れないときも）。
        assert_ne!(pick_next(all_ready, 0), super::BSP_IDLE_TASK);
        assert_ne!(pick_next(all_ready, 1), super::BSP_IDLE_TASK);
        assert_ne!(
            pick_next(all_ready, super::BSP_IDLE_TASK),
            super::BSP_IDLE_TASK
        );
        let none_ready = states([false, false, false, true, false, true]);
        assert_eq!(pick_next(none_ready, 0), super::MAIN_TASK);
        assert_eq!(pick_next(none_ready, 1), super::MAIN_TASK);
        // BSP の落ち先はメインのままである。
        assert_eq!(
            super::default_task_for(common::percpu::BOOTSTRAP_PROCESSOR_SLOT),
            super::MAIN_TASK
        );
    }

    /// AP は足した 1 本を選ばない（W1-c-4）。**担当が BSP だからである**（第 1 層）。
    #[test]
    fn the_application_processor_does_not_choose_the_ring3_task() {
        let ring3_ready = states([false, false, false, true, true, true]);
        assert_eq!(
            super::pick_next(
                |task| ring3_ready[task],
                &PRODUCTION_OWNERS,
                NOBODY_RUNNING,
                1,
                AP_IDLE_TASK
            ),
            AP_IDLE_TASK
        );
    }

    /// 池のタスクは、起動直後（`Uninitialized`）には選ばれない（M3a）。**この段の「振る舞いを変えていない」の
    /// 主張である。**
    #[test]
    fn the_thread_pool_is_not_chosen_while_uninitialized() {
        let all_ready = states([true; THREAD_TASK_FIRST]);
        for current in 0..TASK_COUNT {
            assert!(
                !super::is_thread_task(pick_next(all_ready, current)),
                "from task {current}"
            );
        }
    }

    /// 走れる池のタスクは、メインからも足した 1 本からも選ばれ、輪の順に回る（M3a）。
    /// **走れるのが自分だけなら、落ち先（メイン）へ戻る**（足した 1 本とメインが交互に走る形と同じ）。
    #[test]
    fn a_ready_thread_task_is_chosen_and_the_pool_rotates() {
        let mut only_pool = states([false, false, false, true, false, true]);
        only_pool[THREAD_TASK_FIRST] = TaskState::Ready;
        only_pool[THREAD_TASK_FIRST + 2] = TaskState::Ready;
        assert_eq!(pick_next(only_pool, super::MAIN_TASK), THREAD_TASK_FIRST);
        assert_eq!(pick_next(only_pool, super::RING3_TASK), THREAD_TASK_FIRST);
        assert_eq!(
            pick_next(only_pool, THREAD_TASK_FIRST),
            THREAD_TASK_FIRST + 2
        );
        assert_eq!(
            pick_next(only_pool, THREAD_TASK_FIRST + 2),
            THREAD_TASK_FIRST
        );

        let mut alone = states([false, false, false, true, false, true]);
        alone[THREAD_TASK_FIRST + 1] = TaskState::Ready;
        assert_eq!(pick_next(alone, THREAD_TASK_FIRST + 1), super::MAIN_TASK);

        // **ワーカーと足した 1 本が走れるなら、そちらが先である。**
        let mut with_ring3 = only_pool;
        with_ring3[super::RING3_TASK] = TaskState::Ready;
        assert_eq!(pick_next(with_ring3, super::MAIN_TASK), super::RING3_TASK);
        let mut with_worker = only_pool;
        with_worker[1] = TaskState::Ready;
        assert_eq!(pick_next(with_worker, super::MAIN_TASK), 1);
    }

    /// AP は池のタスクを選ばない（M3a。`ADR-0085` の決定 5）。**担当が BSP だからである**（第 1 層）。
    #[test]
    fn the_application_processor_does_not_choose_a_thread_task() {
        let mut pool_ready = states([false, false, false, true, false, true]);
        for task in THREAD_TASK_FIRST..TASK_COUNT {
            pool_ready[task] = TaskState::Ready;
        }
        assert_eq!(
            super::pick_next(
                |task| pool_ready[task],
                &PRODUCTION_OWNERS,
                NOBODY_RUNNING,
                1,
                AP_IDLE_TASK
            ),
            AP_IDLE_TASK
        );
        // **本番の担当は、池も含めて AP 用アイドル以外が全部 BSP である。**
        for (task, owner) in PRODUCTION_OWNERS.iter().enumerate() {
            let expected = if task == AP_IDLE_TASK {
                super::AP_IDLE_TASK_OWNER
            } else {
                common::percpu::BOOTSTRAP_PROCESSOR_SLOT
            };
            assert_eq!(*owner, expected, "task {task}");
        }
    }

    /// 輪の中で走れる者は、どれも 1 周（走れる者の数の回数）のうちに必ず選ばれる（M3a。2026-10-13 の運用者の指摘）。
    /// **池の 1 本と 2 本が走り続ける形で、メインと足した 1 本が置き去りにならない。** どこから始めても同じである。
    #[test]
    fn every_runnable_task_in_the_ring_is_chosen_within_one_round() {
        for pool in [1usize, 2] {
            // メインと足した 1 本が `Ready`、ワーカーは `Blocked`、池の `pool` 本が `Ready`。
            let mut input = states([true, false, false, true, true, true]);
            for index in 0..pool {
                input[THREAD_TASK_FIRST + index] = TaskState::Ready;
            }
            let mut runnable = [usize::MAX; 2 + THREAD_TASKS];
            runnable[0] = super::MAIN_TASK;
            runnable[1] = super::RING3_TASK;
            for index in 0..pool {
                runnable[2 + index] = THREAD_TASK_FIRST + index;
            }
            let runnable = &runnable[..2 + pool];
            for &start in runnable {
                let mut current = start;
                for round in 0..3 {
                    let mut seen = [false; TASK_COUNT];
                    for _ in 0..runnable.len() {
                        current = pick_next(input, current);
                        seen[current] = true;
                    }
                    for &task in runnable {
                        assert!(
                            seen[task],
                            "pool={pool} start={start} round={round}: task {task} was not chosen within {} picks",
                            runnable.len()
                        );
                    }
                }
            }
        }
    }

    /// futex の理由が同じスロットのものかの判定（アドレスは問わない。別のスロットの futex と、futex 以外の理由は引かない。
    /// M3a の 3-1b。2026-10-20 からは、終わりの印が起こした futex の待ちを数えるのに使う）。
    #[test]
    fn a_wait_set_matches_a_futex_of_its_slot_at_any_address() {
        use super::{Wait, WaitSet};
        let own = WaitSet::single(Wait::Futex {
            slot: 0,
            address: 0x1000,
        });
        assert!(own.waits_on_a_futex_of_slot(0));
        assert!(!own.waits_on_a_futex_of_slot(1));
        let other_slot = WaitSet::single(Wait::Futex {
            slot: 1,
            address: 0x1000,
        });
        assert!(!other_slot.waits_on_a_futex_of_slot(0));
        assert!(!WaitSet::single(Wait::PipeReadable { pipe: 0 }).waits_on_a_futex_of_slot(0));
        let mut mixed = WaitSet::single(Wait::Keyboard);
        assert!(mixed.push(Wait::Futex {
            slot: 2,
            address: 0x2000,
        }));
        assert!(mixed.waits_on_a_futex_of_slot(2));
        assert!(!mixed.waits_on_a_futex_of_slot(0));
    }

    /// プロセスの終わりの印で起こすのは、そのスロットの `Waiting` のタスクだけである（2026-10-20）——理由は問わない。ほかの
    /// スロットの待ちと、`Ready`・`Finished` のタスクは起こさない。
    #[test]
    fn the_process_end_rouses_only_the_waiting_tasks_of_its_slot() {
        use super::{roused_by_process_end, Wait, WaitSet};
        let pipe = WaitSet::single(Wait::PipeReadable { pipe: 0 });
        let mut epoll = WaitSet::single(Wait::Epoll);
        assert!(epoll.push(Wait::Timer { deadline: 10 }));
        let futex = WaitSet::single(Wait::Futex {
            slot: 0,
            address: 0x1000,
        });
        for set in [pipe, epoll, futex] {
            assert_eq!(
                roused_by_process_end(TaskState::Waiting(set), 0, 0),
                Some(set)
            );
            assert_eq!(
                roused_by_process_end(TaskState::Waiting(set), 1, 0),
                None,
                "a waiting task of another slot is left alone"
            );
        }
        assert_eq!(roused_by_process_end(TaskState::Ready, 0, 0), None);
        assert_eq!(roused_by_process_end(TaskState::Finished, 0, 0), None);
    }

    /// 待ちの集合の種類は、先頭の理由の種類である（2026-10-20。`process-end:` の行の数え方）。
    #[test]
    fn a_wait_set_is_counted_by_the_kind_of_its_first_reason() {
        use super::{Wait, WaitKind, WaitSet};
        let mut epoll = WaitSet::single(Wait::Epoll);
        assert!(epoll.push(Wait::Timer { deadline: 10 }));
        assert!(epoll.push(Wait::Keyboard));
        assert_eq!(epoll.kind(), Some(WaitKind::Epoll));
        let mut timerfd = WaitSet::single(Wait::TimerFdReadable { id: 0 });
        assert!(timerfd.push(Wait::Timer { deadline: 10 }));
        assert_eq!(timerfd.kind(), Some(WaitKind::TimerFd));
        assert_eq!(
            WaitSet::single(Wait::SocketWritable {
                conn: 0,
                side: crate::socket::Side::Client
            })
            .kind(),
            Some(WaitKind::Socket)
        );
        assert_eq!(WaitSet::empty().kind(), None);
        assert_eq!(WaitKind::ALL.len(), super::WAIT_KINDS);
        for (index, (kind, _)) in WaitKind::ALL.iter().enumerate() {
            assert_eq!(*kind as usize, index, "ALL is in the order of the counters");
        }
    }

    /// futex の行き詰まりの判定（`ADR-0081` の Addendum）——同じスロットに `Ready` か futex 以外で待つタスクが居るときだけ
    /// 起こしうる。自分・別のスロット・futex だけで待つもの・ワーカーは数えない。
    #[test]
    fn a_futex_sleeper_can_be_woken_only_by_a_ready_or_otherwise_waiting_task_of_its_slot() {
        use super::{Wait, WaitSet, MAIN_TASK, RING3_TASK};
        let futex = Wait::Futex {
            slot: 0,
            address: 0x1000,
        };
        let pipe = Wait::PipeReadable { pipe: 0 };
        let with = |states: [(usize, TaskState, usize); 2]| {
            let mut table = [(TaskState::Uninitialized, 0usize); TASK_COUNT];
            for (task, state, slot) in states {
                table[task] = (state, slot);
            }
            move |task: usize| table[task]
        };
        // スレッドが 1 本だけ（メインだけが Ready で、それが自分）。
        let t = with([(MAIN_TASK, TaskState::Ready, 0), (1, TaskState::Ready, 0)]);
        assert!(!super::could_be_woken_by_others(
            MAIN_TASK,
            0,
            |k| t(k).0,
            |k| t(k).1
        ));
        // 池のタスクが Ready。
        let t = with([
            (MAIN_TASK, TaskState::Ready, 0),
            (THREAD_TASK_FIRST, TaskState::Ready, 0),
        ]);
        assert!(super::could_be_woken_by_others(
            MAIN_TASK,
            0,
            |k| t(k).0,
            |k| t(k).1
        ));
        // 池のタスクが futex だけで待っている——誰も起こせない。
        let t = with([
            (MAIN_TASK, TaskState::Ready, 0),
            (
                THREAD_TASK_FIRST,
                TaskState::Waiting(WaitSet::single(futex)),
                0,
            ),
        ]);
        assert!(!super::could_be_woken_by_others(
            MAIN_TASK,
            0,
            |k| t(k).0,
            |k| t(k).1
        ));
        // 池のタスクがパイプで待っている——書き手が起こせる。
        let t = with([
            (MAIN_TASK, TaskState::Ready, 0),
            (
                THREAD_TASK_FIRST,
                TaskState::Waiting(WaitSet::single(pipe)),
                0,
            ),
        ]);
        assert!(super::could_be_woken_by_others(
            MAIN_TASK,
            0,
            |k| t(k).0,
            |k| t(k).1
        ));
        // 別のスロットの Ready は数えない。
        let t = with([
            (MAIN_TASK, TaskState::Ready, 0),
            (RING3_TASK, TaskState::Ready, 1),
        ]);
        assert!(!super::could_be_woken_by_others(
            MAIN_TASK,
            0,
            |k| t(k).0,
            |k| t(k).1
        ));
        // ワーカー（輪の外）の Ready は数えない。
        let t = with([(MAIN_TASK, TaskState::Ready, 0), (1, TaskState::Ready, 0)]);
        assert!(!super::could_be_woken_by_others(
            MAIN_TASK,
            0,
            |k| t(k).0,
            |k| t(k).1
        ));
        // **メインは `Blocked` のまま走る**——池のタスクから見て、メインの `Blocked` は起こしうる（実測で踏んだ。
        // 2026-10-14。メインの欄は起動の協調デモの後ずっと `Blocked` である）。
        let t = with([
            (MAIN_TASK, TaskState::Blocked, 0),
            (THREAD_TASK_FIRST, TaskState::Ready, 0),
        ]);
        assert!(super::could_be_woken_by_others(
            THREAD_TASK_FIRST,
            0,
            |k| t(k).0,
            |k| t(k).1
        ));
        // 池のタスクの `Blocked` は走れない（池は `Blocked` にならないが、形として）。
        let t = with([
            (MAIN_TASK, TaskState::Ready, 0),
            (THREAD_TASK_FIRST, TaskState::Blocked, 0),
        ]);
        assert!(!super::could_be_woken_by_others(
            MAIN_TASK,
            0,
            |k| t(k).0,
            |k| t(k).1
        ));
    }

    /// futex のキーはスロットとアドレスの組である——同じアドレスでも別のスロットは起こさない。
    #[test]
    fn a_futex_wait_matches_only_the_same_slot_and_address() {
        use super::{Wait, WaitSet};
        let waiting = TaskState::Waiting(WaitSet::single(Wait::Futex {
            slot: 0,
            address: 0x2000,
        }));
        assert!(super::waits_on(
            waiting,
            Wait::Futex {
                slot: 0,
                address: 0x2000
            }
        ));
        assert!(!super::waits_on(
            waiting,
            Wait::Futex {
                slot: 1,
                address: 0x2000
            }
        ));
        assert!(!super::waits_on(
            waiting,
            Wait::Futex {
                slot: 0,
                address: 0x2004
            }
        ));
        // **`Futex` を足しても `Wait` は 16 バイトのままである**（`Timer` の締切と同じ大きさ。スロットを `u8` にした理由）。
        assert_eq!(core::mem::size_of::<Wait>(), 16);
        let mut set = WaitSet::single(Wait::Futex {
            slot: 0,
            address: 0x2000,
        });
        assert!(!set.has_a_reason_other_than_futex());
        assert!(set.push(Wait::Keyboard));
        assert!(set.has_a_reason_other_than_futex());
    }

    /// tid の式（`ADR-0085` の決定 8）——1 にはならず、池の番号と世代の組ごとに別の値で、世代が進むと使い回さない。
    #[test]
    fn a_thread_tid_is_unique_per_pool_index_and_generation_and_never_one() {
        let mut seen = std::collections::BTreeSet::new();
        for generation in 0..64 {
            for index in 0..THREAD_TASKS {
                let tid = super::thread_tid_for(index, generation);
                assert_ne!(
                    tid,
                    super::MAIN_THREAD_TID,
                    "index {index}, generation {generation}"
                );
                assert!(tid >= 2);
                assert!(
                    seen.insert(tid),
                    "tid {tid} repeats (index {index}, generation {generation})"
                );
            }
        }
        assert_eq!(super::thread_tid_for(0, 0), 2);
        assert_eq!(
            super::thread_tid_for(THREAD_TASKS - 1, 0),
            1 + THREAD_TASKS as u64
        );
        assert_eq!(super::thread_tid_for(0, 1), 2 + THREAD_TASKS as u64);
    }

    /// 遠征の状態と回復点の置き場（M3a）——池のタスクは自分の番号、ほかはスロットである。
    #[test]
    fn the_excursion_home_of_a_task_is_its_pool_index_or_its_slot() {
        use crate::arch::x86_64::ExcursionHome;
        for task in 0..TASK_COUNT {
            let home = super::excursion_home_of(task);
            if super::is_thread_task(task) {
                assert_eq!(
                    home,
                    ExcursionHome::Thread(task - THREAD_TASK_FIRST),
                    "task {task}"
                );
            } else {
                assert!(
                    matches!(home, ExcursionHome::Slot(_)),
                    "task {task}: {home:?}"
                );
            }
        }
        // **池のカーネルスタックは、ガードページの 1 ページ上から上端までである。**
        for index in 0..THREAD_TASKS {
            let (bottom, top) = super::thread_task_stack_range(index);
            assert_eq!(top - bottom, super::RING3_TASK_STACK_SIZE as u64);
            assert_eq!(bottom % 4096, 0);
            assert!(crate::arch::x86_64::excursion_recovery_belongs_to(
                0,
                ExcursionHome::Thread(index)
            ));
            assert_eq!(
                crate::arch::x86_64::excursion_stack_range_for(ExcursionHome::Thread(index), 0),
                (bottom, top)
            );
        }
        // **範囲外の池の番号の回復点は、どのアドレスも受けない。**
        assert!(!crate::arch::x86_64::excursion_recovery_belongs_to(
            0x1000,
            ExcursionHome::Thread(THREAD_TASKS)
        ));
    }

    /// 輪の形そのもの（M3a）——足した 1 本、池、メインの順で、ワーカーとアイドルは入らない。
    #[test]
    fn the_user_ring_lists_the_ring3_task_the_pool_and_main_in_order() {
        // **切り離しのタスクは 2026-12-01 から [`super::DETACHED_TASKS`] 本で、輪の頭に並ぶ。**
        assert_eq!(
            super::USER_RING_LEN,
            super::DETACHED_TASKS + THREAD_TASKS + 1
        );
        assert_eq!(super::user_ring_member(0), super::RING3_TASK);
        for index in 0..super::DETACHED_TASKS {
            assert_eq!(super::user_ring_member(index), super::detached_task(index));
        }
        for index in 0..THREAD_TASKS {
            assert_eq!(
                super::user_ring_member(super::DETACHED_TASKS + index),
                THREAD_TASK_FIRST + index
            );
        }
        assert_eq!(
            super::user_ring_member(super::USER_RING_LEN - 1),
            super::MAIN_TASK
        );
        for position in 0..super::USER_RING_LEN {
            assert_eq!(
                super::user_ring_position(super::user_ring_member(position)),
                Some(position)
            );
        }
        for task in 1..=WORKER_COUNT {
            assert_eq!(super::user_ring_position(task), None);
        }
        assert_eq!(super::user_ring_position(AP_IDLE_TASK), None);
        assert_eq!(super::user_ring_position(super::BSP_IDLE_TASK), None);
    }

    #[test]
    fn from_main_the_first_runnable_worker_is_chosen() {
        assert_eq!(
            pick_next(states([false, true, true, true, true, true]), 0),
            1
        );
        assert_eq!(
            pick_next(states([false, false, true, true, true, true]), 0),
            2
        );
        assert_eq!(
            pick_next(states([false, true, false, true, true, true]), 0),
            1
        );
    }

    /// ワーカーの間は巡回する（round-robin）。
    #[test]
    fn workers_rotate() {
        assert_eq!(
            pick_next(states([false, true, true, true, true, true]), 1),
            2
        );
        assert_eq!(
            pick_next(states([false, true, true, true, true, true]), 2),
            1
        );
    }

    /// 現タスクが再選択されうる。他に走れるワーカーがおらず自分だけが
    /// 実行可能なら、`pick_next` は現タスクを返す。呼び出し側
    /// （`schedule_switch`）が `next == current` を no-op として扱うことで
    /// 成立している契約なので、状態機械化でもこの性質を保つこと。
    #[test]
    fn the_current_worker_is_returned_when_it_is_the_only_runnable_one() {
        assert_eq!(
            pick_next(states([false, true, false, true, true, true]), 1),
            1
        );
        assert_eq!(
            pick_next(states([false, false, true, true, true, true]), 2),
            2
        );
    }

    /// 実行不可のワーカーは飛ばされる。
    #[test]
    fn an_unrunnable_worker_is_skipped() {
        assert_eq!(
            pick_next(states([false, false, true, true, true, true]), 1),
            2
        );
        assert_eq!(
            pick_next(states([false, true, false, true, true, true]), 2),
            1
        );
    }

    /// `Ready` 以外はすべて選ばれない。状態を増やしたときに
    /// `is_runnable` の更新を忘れると、ここが落ちる。
    #[test]
    fn only_ready_is_runnable() {
        assert!(TaskState::Ready.is_runnable());
        assert!(!TaskState::Uninitialized.is_runnable());
        assert!(!TaskState::Blocked.is_runnable());
        assert!(!TaskState::Finished.is_runnable());
        // **待っているタスクは選ばれない（W2-b）。** それが待つということである。
        assert!(!TaskState::Waiting(super::WaitSet::single(super::Wait::Keyboard)).is_runnable());
        // **`Blocked` と `Waiting` は別の状態である**（`ADR-0061` の決定 3）。
        assert_ne!(
            TaskState::Blocked,
            TaskState::Waiting(super::WaitSet::single(super::Wait::Keyboard))
        );
    }

    /// Ctrl+C の届け先（2026-12-01）。**走れる子が居れば届けず、畳む形に任せる。** 子のどれもが待っていれば、前景から
    /// （切り離しを先に見る構成では切り離しから）、キーボードを待っていない子を選ぶ。子でないタスクは見ない。
    #[test]
    fn ctrl_c_waits_for_the_fold_while_a_child_can_run() {
        use super::{choose_waiting_child, ChildView, TaskState, Wait, WaitSet};
        let pipe = TaskState::Waiting(WaitSet::single(Wait::Timer { deadline: 1 }));
        let keyboard = TaskState::Waiting(WaitSet::single(Wait::Keyboard));
        let child = |slot, state| ChildView {
            slot,
            is_child: true,
            state,
        };
        let none = |slot| ChildView {
            slot,
            is_child: false,
            state: TaskState::Ready,
        };
        // `spin | cat` の形: 前景の `cat` が待ち、切り離しの `spin` が走れる。**届けない。**
        assert_eq!(
            choose_waiting_child(child(0, pipe), &[child(1, TaskState::Ready)], false),
            None
        );
        // 両方が待っている（コンポジタと zeyes-min）。**前景から、構成によっては切り離しから。**
        assert_eq!(
            choose_waiting_child(child(0, pipe), &[child(1, pipe)], false),
            Some(0)
        );
        assert_eq!(
            choose_waiting_child(child(0, pipe), &[child(1, pipe)], true),
            Some(1)
        );
        // 前景が走れる。**届けない**（畳む形が前景を止める）。
        assert_eq!(
            choose_waiting_child(child(0, TaskState::Ready), &[child(1, pipe)], false),
            None
        );
        // 子でないタスクが走れても、見ない（シェル自身や、空いた切り離しのタスク）。
        assert_eq!(
            choose_waiting_child(child(0, pipe), &[none(1)], false),
            Some(0)
        );
        assert_eq!(
            choose_waiting_child(none(0), &[child(1, pipe), none(2)], false),
            Some(1)
        );
        // キーボードを待っている子には届けない（2026-11-06 の決まり）。
        assert_eq!(
            choose_waiting_child(child(0, keyboard), &[none(1)], false),
            None
        );
        assert_eq!(
            choose_waiting_child(child(0, keyboard), &[child(1, pipe)], false),
            Some(1)
        );
    }

    /// 子が全部走れる形（`spin | spin`。2026-12-01）。**どちらの構成でも待っている子へは届けず、頼みは残る。** 残った頼みは、
    /// ティックが Ring 3 の子を割り込んだときに畳む形が取る（`interrupts::should_fold_excursion`。1 回の押しで 1 本。両方が
    /// 回っていれば 2 回押す。2026-11-06 より前からの形）。
    #[test]
    fn ctrl_c_leaves_children_that_all_run_to_the_fold() {
        use super::{choose_waiting_child, ChildView, TaskState};
        let running = |slot| ChildView {
            slot,
            is_child: true,
            state: TaskState::Ready,
        };
        for detached_first in [false, true] {
            assert_eq!(
                choose_waiting_child(running(0), &[running(1)], detached_first),
                None
            );
            assert_eq!(
                choose_waiting_child(
                    running(0),
                    &[running(1), running(2), running(3)],
                    detached_first
                ),
                None
            );
        }
    }

    /// 集合は「入っているか」で引く（`ADR-0066` の Y-b）。
    ///
    /// **起こす条件そのものである**（`waits_on`）。**入れた 2 本の両方で真になり、
    /// 入れていない理由では偽になる。**
    #[test]
    fn ctrl_c_reaches_a_waiter_unless_the_keyboard_is_among_its_reasons() {
        let mut socket = super::WaitSet::empty();
        assert!(socket.push(super::Wait::SocketAcceptable { listener: 0 }));
        assert!(super::interrupt_reaches(TaskState::Waiting(socket)));
        let mut both = socket;
        assert!(both.push(super::Wait::Keyboard));
        assert!(!super::interrupt_reaches(TaskState::Waiting(both)));
        assert!(!super::interrupt_reaches(TaskState::Waiting(
            super::WaitSet::single(super::Wait::Keyboard)
        )));
        assert!(!super::interrupt_reaches(TaskState::Ready));
    }

    #[test]
    fn a_wait_set_holds_more_than_one_reason() {
        let mut set = super::WaitSet::empty();
        assert!(set.is_empty());
        assert!(set.push(super::Wait::Keyboard));
        assert!(set.push(super::Wait::SocketAcceptable { listener: 0 }));
        assert_eq!(set.len(), 2);
        assert!(set.contains(super::Wait::Keyboard));
        assert!(set.contains(super::Wait::SocketAcceptable { listener: 0 }));
        // **入れていない理由では起こさない。**
        assert!(!set.contains(super::Wait::SocketAcceptable { listener: 1 }));
        assert!(!set.contains(super::Wait::Timer { deadline: 1 }));
    }

    /// 同じ理由は 2 度入らない（集合である）。**満杯なら断る。**
    #[test]
    fn a_wait_set_is_a_set_and_has_a_limit() {
        let mut set = super::WaitSet::single(super::Wait::Keyboard);
        assert_eq!(set.len(), 1);
        assert!(set.push(super::Wait::Keyboard));
        assert_eq!(set.len(), 1, "同じ理由を足しても増えない");
        for conn in 0..(super::MAX_WAIT_REASONS as u8 - 1) {
            assert!(set.push(super::Wait::SocketReadable {
                conn,
                side: crate::socket::Side::Client,
            }));
        }
        assert_eq!(set.len(), super::MAX_WAIT_REASONS);
        // **満杯の先は断る**（`poll` は `-EINVAL` を返す）。
        assert!(!set.push(super::Wait::Timer { deadline: 1 }));
        assert_eq!(set.len(), super::MAX_WAIT_REASONS);
    }

    /// 余ったスロットに残る前の値を、比較と締切の引き方が見ない。
    ///
    /// **固定長なので、`push` していないスロットには前の値が残る**（[`super::WaitSet`] の doc）。
    /// **全部を比べると「1 本の集合」と「2 本の集合」が等しくなりうる。**
    #[test]
    fn a_wait_set_only_looks_at_the_reasons_it_holds() {
        let one = super::WaitSet::single(super::Wait::Keyboard);
        let mut two = one;
        assert!(two.push(super::Wait::Timer { deadline: 7 }));
        assert_ne!(one, two);
        // **締切も前列からだけ引く。**
        assert_eq!(one.timer_deadline(), None);
        assert_eq!(two.timer_deadline(), Some(7));
        // **同じ 1 本なら等しい**（`single` は余りを同じ値で埋める）。
        assert_eq!(one, super::WaitSet::single(super::Wait::Keyboard));
    }

    /// 状態の欄の大きさを留める。
    ///
    /// **[`super::MAX_WAIT_REASONS`] の 2 つ目の根拠を機械で留める**——**以前は `scheduler::states()` が
    /// `[TaskState; TASK_COUNT]` を値で返し、この大きさがそのまま `schedule_switch` のフレームに乗っていた。**
    /// **遠征スタックの残りは 904 バイトである**（`ADR-0066` の Q4。2026-09-21 の値）。**理由を 8 本に増やすと
    /// 816 バイトになり、ここが落ちる。**
    ///
    /// **M3a で池の 4 本が増え、6 本の 432 バイトから 10 本の 720 バイトになった**（1 本 72 バイト）。**配列は
    /// 枠に乗らなくなった**（`pick_next` は添字から引く関数で受け、`scheduler::states()` は消した。2026-10-13）。
    /// 欄 1 本の大きさと、配列にしたときの大きさを、記録として留めておく。**[`THREAD_TASKS`] を増やすときは、ここも動く。**
    /// **2026-12-01 に切り離しのタスクが 2 本増え（スロットを 4 にした）、12 本の 864 バイトになった。**
    #[test]
    fn the_state_array_stays_small_enough_for_the_switch_frame() {
        use core::mem::size_of;
        assert_eq!(size_of::<super::Wait>(), 16);
        assert_eq!(size_of::<TaskState>(), 72);
        assert!(
            size_of::<[TaskState; TASK_COUNT]>() <= 864,
            "状態の配列が {} バイトある（864 を越えたら遠征スタックを測り直すこと）",
            size_of::<[TaskState; TASK_COUNT]>()
        );
    }

    /// `Uninitialized` が残っていても安全側に倒れる。`static` の初期値が
    /// `pick_next` から観測されないことに依存していないことの確認である。
    #[test]
    fn uninitialized_slots_are_never_chosen() {
        let all_empty = [TaskState::Uninitialized; TASK_COUNT];
        assert_eq!(pick_next(all_empty, 0), 0);
        assert_eq!(pick_next(all_empty, 1), 0);
    }

    /// `Blocked` と `Finished` は選択可否では区別されない。区別が要るのは
    /// 会計と記録であって、選択ではない（まとめていた `false` を分けた目的）。
    #[test]
    fn blocked_and_finished_are_both_unselectable_but_distinct() {
        let mut with_blocked = [TaskState::Blocked; TASK_COUNT];
        with_blocked[1] = TaskState::Finished;
        assert_eq!(pick_next(with_blocked, 0), 0);
        assert_ne!(TaskState::Blocked, TaskState::Finished);
    }

    /// 欄が 0 のタスクへ移るときは、カーネルの表を載せる（W1-c-2）。
    #[test]
    fn a_task_with_no_user_space_loads_the_kernel_table() {
        assert_eq!(super::page_table_root_to_load(0, 0xf000), 0xf000);
    }

    /// 欄が 0 でないタスクへ移るときは、その値を載せる（W1-c-2）。
    #[test]
    fn a_task_with_a_user_space_loads_its_own_table() {
        assert_eq!(
            super::page_table_root_to_load(0x1234_5000, 0xf000),
            0x1234_5000
        );
    }

    /// Ring 3 のスロット 1 を使うのは [`super::RING3_TASK`] だけで、2 から先も切り離しのタスクだけが使う（W1-c-3。
    /// 2026-12-01 からスロットが 4 つ）。
    #[test]
    fn only_the_added_task_uses_the_second_ring3_slot() {
        // **添字は [`super::RING3_TASK`] から引く（W2-a で直した）。** **`TASK_COUNT - 1` で
        // 書いていたが、W2-a で末尾が BSP 用アイドルになったので、そのままでは別のタスクに
        // スロット 1 を期待してしまう。**
        for task in 0..TASK_COUNT {
            let expected = if task == super::RING3_TASK {
                1
            } else {
                super::detached_index_of(task).map_or(0, |index| index + 1)
            };
            assert_eq!(super::ring3_slot_of(task), expected, "task {task}");
        }
        assert!(super::ring3_slot_of(super::RING3_TASK) < crate::arch::x86_64::USER_TASK_SLOTS);
        assert_eq!(super::ring3_slot_of(super::BSP_IDLE_TASK), 0);
    }

    /// 切り離しのタスクの番号と添字とスロット（2026-11-30）。**番号から添字、添字から番号へ戻り、スロットは番号 + 1 である。**
    /// 切り離しの 0 本目は [`super::RING3_TASK`] のままで、2 本目から後は池の後ろに並ぶ。どれも池と重ならない。
    #[test]
    fn detached_tasks_map_to_their_slots_and_back() {
        use super::{
            detached_index_of, detached_task, is_detached_slot, is_thread_task, ring3_slot_of,
            slot_of_handle, DETACHED_TASKS, RING3_TASK, TASK_COUNT,
        };
        assert_eq!(DETACHED_TASKS, crate::arch::x86_64::USER_TASK_SLOTS - 1);
        assert_eq!(detached_task(0), RING3_TASK);
        for index in 0..DETACHED_TASKS {
            let task = detached_task(index);
            assert!(task < TASK_COUNT);
            assert!(!is_thread_task(task));
            assert_eq!(detached_index_of(task), Some(index));
            assert_eq!(ring3_slot_of(task), index + 1);
            assert!(is_detached_slot(index + 1));
        }
        // **切り離しでない添字は番号を持たず、スロット 0 を使う。**
        let others = (0..TASK_COUNT).filter(|task| detached_index_of(*task).is_none());
        assert_eq!(others.clone().count(), TASK_COUNT - DETACHED_TASKS);
        for task in others {
            assert_eq!(ring3_slot_of(task), 0);
        }
        // **スロット 0 と、スロットの数から先は、切り離しのスロットではない。**
        assert!(!is_detached_slot(0));
        assert!(!is_detached_slot(crate::arch::x86_64::USER_TASK_SLOTS));
        // **ハンドルの下の 8 ビットがスロットで、その上の世代は見ない。**
        assert_eq!(slot_of_handle(super::ring3_task_handle(1, 7)), Some(1));
        assert_eq!(slot_of_handle(super::ring3_task_handle(0, 7)), None);
        assert_eq!(
            slot_of_handle(super::ring3_task_handle(
                crate::arch::x86_64::USER_TASK_SLOTS,
                7
            )),
            None
        );
    }

    /// タスクの種類（メイン・ワーカー・2 つのアイドル・切り離し・池のスレッド）は重ならず、どの添字もちょうど 1 つの種類に
    /// 入る（2026-12-01）。**池の終わり（[`super::DETACHED_TASK_TAIL`]）から後は切り離しのタスクで、スレッドとは見なさない。**
    /// スロットの数を変えても、このテストが同じことを見る。
    #[test]
    fn every_task_index_has_exactly_one_kind() {
        use super::{
            detached_index_of, is_thread_task, AP_IDLE_TASK, BSP_IDLE_TASK, DETACHED_TASKS,
            DETACHED_TASK_TAIL, MAIN_TASK, TASK_COUNT, THREAD_TASKS, THREAD_TASK_FIRST,
        };
        assert_eq!(DETACHED_TASK_TAIL, THREAD_TASK_FIRST + THREAD_TASKS);
        let mut counts = [0usize; 5];
        for task in 0..TASK_COUNT {
            let kinds = [
                task == MAIN_TASK,
                (1..=WORKER_COUNT).contains(&task),
                task == AP_IDLE_TASK || task == BSP_IDLE_TASK,
                detached_index_of(task).is_some(),
                is_thread_task(task),
            ];
            let hits = kinds.iter().filter(|hit| **hit).count();
            assert_eq!(hits, 1, "task {task} has {hits} kind(s)");
            for (kind, hit) in kinds.iter().enumerate() {
                counts[kind] += usize::from(*hit);
            }
        }
        assert_eq!(counts, [1, WORKER_COUNT, 2, DETACHED_TASKS, THREAD_TASKS]);
        assert!(!is_thread_task(DETACHED_TASK_TAIL));
    }

    /// 輪には、切り離しのタスク・池・メインが 1 回ずつ入り、位置と添字が行き来する（2026-11-30）。
    #[test]
    fn every_ring3_task_appears_once_in_the_user_ring() {
        use super::{user_ring_member, user_ring_position, USER_RING_LEN};
        for position in 0..USER_RING_LEN {
            assert_eq!(
                user_ring_position(user_ring_member(position)),
                Some(position)
            );
        }
        for index in 0..super::DETACHED_TASKS {
            assert_eq!(user_ring_position(super::detached_task(index)), Some(index));
        }
    }

    /// 遠征に入っていないタスクは、カーネルスタックに居る（W1-c-3b）。
    #[test]
    fn a_task_outside_any_excursion_is_expected_on_its_kernel_stack() {
        assert_eq!(super::expected_stack(0), super::ExpectedStack::Kernel);
    }

    /// 最初の遠征の最中は、添字 0 の遠征スタックに居る（W1-c-3b）。
    ///
    /// **W1-b の数え方ではここが食い違っていた**——**欄が 0 のままで、カーネルスタックを期待した。**
    #[test]
    fn the_first_excursion_is_expected_on_excursion_stack_zero() {
        assert_eq!(
            super::expected_stack(1),
            super::ExpectedStack::Excursion { index: 0 }
        );
    }

    /// 子の遠征の最中は添字 1、子から戻った親は添字 0 に居る（W1-c-3b）。
    ///
    /// **子から戻った親は、欄が 1 に戻る**（出口は戻した数を控える）——**添字 0 である。**
    #[test]
    fn a_nested_excursion_uses_the_next_stack_and_the_parent_returns_to_the_first() {
        assert_eq!(
            super::expected_stack(2),
            super::ExpectedStack::Excursion { index: 1 }
        );
        assert_eq!(
            super::expected_stack(1),
            super::ExpectedStack::Excursion { index: 0 }
        );
    }
}
