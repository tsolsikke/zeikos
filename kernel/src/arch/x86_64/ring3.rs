//! Ring 3 への単発遠征と、予期した #GP による終了処理（M5-e-3）。
//!
//! カーネル（Ring 0、メイン）が一時的に Ring 3 へ落ち、特権命令（`cli`）で
//! #GP を起こし、制御された形でカーネルへ戻る往復を 1 回だけ行う。ADR-0019 §1 の
//! 「Ring 3 に落ちて、特権命令で #GP になり、戻れる」を検証する。
//!
//! # 遷移の機構
//!
//! iretq 用の偽フレーム（SS/RSP/RFLAGS/CS/RIP）を積んで `iretq` する。CS/SS の
//! RPL=3 と DPL=3 により CPU が Ring 3 へ下りる。**long mode の iretq は特権変化の
//! 有無にかかわらず常に SS:RSP を pop する**ので、フレームのユーザー SS/RSP が
//! 使われて Ring 3 はユーザースタックで動く（M5-c/d のカーネルタスクが動くのも
//! 同じ理由で、そちらは正しいカーネル SS/RSP が pop されている）。
//!
//! # 戻り（例外による終了処理）の機構
//!
//! 例外ハンドラ（`exception_entry`）は `-> !` の fail-fast で、復元も iretq も
//! 持たない。そこを壊さずに戻るため、setjmp/longjmp 相当を使う。遠征に入る前に
//! callee-saved レジスタと RSP、復帰 RIP を `RECOVERY`（`CURRENT_RECOVERY` が指す控え）へ保存し（setjmp 相当）、
//! #GP ハンドラが遠征中と判定したら `RECOVERY` から復元して復帰 RIP へ飛ぶ
//! （longjmp 相当）。例外スタブには一切触れない。
//!
//! # 判定と主張を分ける（S8-a）
//!
//! 終了処理してよいかの判定は `exception_entry` が持ち、**どこで終了させられたかの主張は
//! 呼び出し側が持つ。** ハンドラはベクタ・フォルト RIP・CS・RSP を記録するだけで、
//! 予期した位置かどうかは見ない。**遠征ごとに予期する位置は違い、それは呼び出し側の
//! 知識だからである。** 分けておくと、遠征が増えても判定側を触らずに済む。
//!
//! # RSP0 の実利用
//!
//! Ring 3 の #GP は特権を上げる（3→0）ので、CPU は TSS.RSP0 のスタックへ
//! 切り替える。これが `set_active_kernel_entry_stack_top`（M5-c で配線、M5-d でスイッチごとに更新、
//! M5-e-1 で TSS を新 index へ）の初めての実挙動での回収点である。遠征専用の
//! カーネルスタックを RSP0 に据えるのは、メイン（Ring 0）の休眠フレームを
//! ハンドラが踏み潰すのを避けるため（メインの Ring 0 連鎖が RSP0 スタック上に
//! 残るのは、実ユーザータスクと違ってこの遠征に固有の事情）。

use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::arch::x86_64::gdt;

/// ユーザーコードの仮想アドレス（`PML4[USER_PML4_INDEX]` サブツリー。M5-e-2 が
/// 残した中間テーブルを再利用する）。`cli` 1 命令を置く。
pub const USER_CODE_VIRT: u64 = 0x0000_0080_0000_0000;
/// ユーザースタックの仮想アドレス（同サブツリー内、コードの 1 MiB 上）。
pub const USER_STACK_VIRT: u64 = 0x0000_0080_0010_0000;
/// 読み取り専用でマップするユーザーページの仮想アドレス（S9-a）。
///
/// `map_4kib` の `writable: false` が実際に W=0 のリーフを作ることを、**Ring 3 からの
/// 書き込みが #PF になる**ことで確かめるための的である。**カーネルからは書かない**
/// （`CR0.WP` は BSP と各 AP で立っているので Ring 0 の書きも落ちるが、それを確かめる判定は
/// まだ無い。`ActivePageTable::map_4kib` の doc に書いてある）。
pub const USER_READONLY_VIRT: u64 = 0x0000_0080_0000_3000;
/// ユーザースタックの上端（1 ページ）。iretq 偽フレームの RSP に使う。
pub const USER_STACK_TOP: u64 = USER_STACK_VIRT + 4096;

/// 遠征専用カーネルスタック 1 本の大きさ。#GP が RSP0 経由でここへ切り替わる。
///
/// # 64 KiB は実測で決めた（S11-5）
///
/// **16 KiB では足りず、静かに溢れた。** `spawn` が来るまで、このスタックに
/// 乗るのは `syscall_entry` と `dispatch`、あるいは例外による終了処理のハンドラだけだった。
/// **`spawn` は同じスタックの上でローダー一式を走らせる**——`load_user_program`・
/// `load_user_program_into`・`run_loaded_program`、そして
/// `UserProcess`（`FileTable` を含む）と `Quarantine` を抱える。
///
/// **溢れた先は静的領域で、[`ExcursionState::depth`] が壊れた**（実測。
/// `docs/troubleshooting.md`）。**メインのカーネルスタックと同じ 64 KiB にする**
/// ——起動時の `load_user_program` はあちらの上で問題なく走っており、
/// **同じ処理が乗るなら同じ大きさが要る**（`kernel/src/arch/x86_64/stack.rs`）。
///
/// **実際に使う量は毎起動測って判定行に出す**（[`fill_excursion_stack`] と
/// [`excursion_stack_high_water`]）。**推測ではなく観測で持つ。**
const EXCURSION_STACK_SIZE: usize = 64 * 1024;

/// 遠征スタックを埋める既知のバイト（S11-5）。
///
/// # なぜ 0 でも 0xFF でもないか
///
/// **どちらも普通に書かれる値である。** ゼロ埋めされた領域と区別できず、
/// **「使われた」と「元からそうだった」が混ざる。** ヒープの毒値（`0xDE`）と
/// 同じ考え方で、**偶然そうなる確率が低い値を選ぶ。**
const EXCURSION_STACK_FILL: u8 = 0xE5;

/// 遠征スタックの下に置く、ガードページの大きさ（ほかのスタックと同じ 1 ページ）。
const EXCURSION_GUARD_SIZE: usize = crate::arch::x86_64::stack::GUARD_SIZE;

/// 遠征スタック 1 本（ガードページと、スタックの本体）。
///
/// **`align(4096)` で先頭をページの境界に載せ、下の 1 ページを起動時に外す**（[`install_excursion_guard_pages`]。
/// 2026-10-06）。カーネルスタック・ワーカー・足した 1 本と同じ作りである。**あふれた瞬間にページフォルトになり、
/// ハンドラが、どのスタックかを名指しして止まる。**
///
/// **以前は 16 バイト境界の配列で、ガードページを置けなかった。** 代わりに、最下部の 256 バイトを埋めた値で見て
/// いた（戻ってから気づく形で、あふれた先の静的な領域は、もう書かれていた）。その区間と判定は消した。**埋めた値で
/// 使用量を測る仕組みは残してある**（[`excursion_stack_high_water`]）。
///
/// フィールドは値としては読まず、静的領域のアドレスだけを取る（RSP0 用のスタック領域）。dead_code はそのための許容。
#[repr(C, align(4096))]
#[allow(dead_code)]
struct ExcursionStack {
    /// ガードページ。**起動時に外す。** 外すまでは 0 のままで、誰も触らない。
    guard: [u8; EXCURSION_GUARD_SIZE],
    /// スタックの本体。
    stack: [u8; EXCURSION_STACK_SIZE],
}

/// 遠征の入れ子の深さの上限（S11-2）。
///
/// # なぜ深さが要るのか
///
/// **「呼んだ側が待つ」形の `spawn` は、遠征の入れ子そのものである。**
/// 親の `int 0x80` の処理の中で子を Ring 3 で走らせ、子が終わったら親の続きへ戻る。
///
/// # なぜ 2 か
///
/// **実際の最大が 2 である**（S11-11 で構造が決まった）。**`init` はカーネル側に
/// 居て、深さを消費しない**——`kernel_main` から `spawn` を呼ぶ。
/// **シェルが深さ 1、シェルが起動する `ls`・`cat`・`hello` が深さ 2 である。**
///
/// **`init` を Ring 3 へ置くと足りない。** そちらは `init` が 1、シェルが 2、
/// シェルの子が 3 になる。**`init` をカーネル側に置いたのは、この深さのためである。**
///
/// **書き直した記録を残す（S11 の締め）。** ここにはかつて
/// **「見込みの最大は 2 である——`init` が子を 1 つ起こし、その子が終わるまで待つ。
/// 孫は今のところ要らない（シェルが子を起こすときは `init` が待っている親では
/// なくなる形も考えられるが、S11 の到達条件はそこまで要求しない）」**と書いてあった。
/// **その括弧の中で退けた形が、S11 が実際に作った形である。**
/// **上限 2 という結論は変わらなかったが、理由が別の構造を指していた。**
/// **「検査が前提を持ったまま古くなる」の doc 版である**
/// （`docs/verification-coverage.md`）——**あちらは壊していないのに落ちるので
/// 気づけるが、doc は落ちない。段階の完了時の `.rs` の grep が拾った。**
///
/// **固定配列の様式に合わせる**（`MAX_CPUS`・`WORKER_COUNT`・`MAX_OPEN_FILES`）。
/// **深さ 1 つにつき遠征スタックを `EXCURSION_STACK_SIZE` だけ静的に持つ**ので、
/// **増やすと `.bss` がそのぶん増える**（S10-a でガードページの位置が動いた件と同じ面）。
///
/// # 越えたらどうするか
///
/// **[`run_excursion`] の契約である。** 呼び出し側が [`excursion_depth`] で確かめてから呼ぶ。
/// **越えて呼ぶと、上限を越えた添字で静的配列に触ることになるので、
/// 呼び出し側が防ぐ**（`spawn` は `-EAGAIN` を返す形になる）。
///
/// # 契約（境界の定数。2026-09-30）
///
/// - 共通の側は、遠征に入る前に今の深さと比べ、越えるなら入らない（`spawn` は断る）。
pub const MAX_EXCURSION_DEPTH: usize = 2;

/// 遠征専用のカーネルスタック（`.bss`）。**1 本ごとに、下にガードページを持つ**（[`ExcursionStack`]）。
///
/// **深さごとに 1 本持つ（S11-2）。** 入れ子のとき、**子がカーネルへ入るときに
/// 親のスタックへ切り替わってはならない**——親はそのスタックの上で
/// `spawn` の処理をしている最中である。
/// **W1-a でスロットごとに分けた。** **W1-a の時点では [`USER_TASK_SLOTS`] が 1 で、
/// 本数も置き場も変わらなかった**——**`.bss` は 1 バイトも増えなかった。**
/// **W1-c-1 で [`USER_TASK_SLOTS`] を 2 にしたので、本数が倍になった。**
/// **2 つ目のスロットを使うのは、足した 1 本のタスクだけである**（W1-c-4。**`concurrent-test` の
/// 構成でだけ走る**。既定の起動では [`current_excursion_slot`] が必ず 0 を返す）。
static mut EXCURSION_STACKS: [[ExcursionStack; MAX_EXCURSION_DEPTH]; USER_TASK_SLOTS] = [const {
    [const {
        ExcursionStack {
            guard: [0; EXCURSION_GUARD_SIZE],
            stack: [0; EXCURSION_STACK_SIZE],
        }
    }; MAX_EXCURSION_DEPTH]
};
    USER_TASK_SLOTS];

/// setjmp/longjmp 相当の回復点。**フィールドのオフセットは `global_asm!` の
/// `[rax + N]` と一対一で対応している。** 並べ替えると asm が別の場所を読む。
#[repr(C)]
struct Recovery {
    rsp: u64,        // +0
    rbx: u64,        // +8
    rbp: u64,        // +16
    r12: u64,        // +24
    r13: u64,        // +32
    r14: u64,        // +40
    r15: u64,        // +48
    resume_rip: u64, // +56
}

/// 回復点、池のスレッドのタスクごと（M3a。[`ExcursionHome::Thread`]）。**1 つずつである**——スレッドは入れ子の遠征を
/// 持たない（`run_excursion` はスレッドのタスクからは呼べない。`clone` の入口は、初期の文脈で Ring 3 へ入る）。
/// **誰も据えない**——池のタスクは回復点を持たず（欄は 0 のまま。`excursion_recovery_belongs_to` は 0 を「まだ誰も
/// 入っていない」として受ける）、Ring 3 を出る道は longjmp ではなく切り替えである（[`leave_user_mode`] の注記）。
/// 置き場は、2 CPU 以上の段で回復点の形が要るようになったときのために残してある。
static mut THREAD_RECOVERIES: [Recovery; crate::task::THREAD_TASKS] = [const {
    Recovery {
        rsp: 0,
        rbx: 0,
        rbp: 0,
        r12: 0,
        r13: 0,
        r14: 0,
        r15: 0,
        resume_rip: 0,
    }
}; crate::task::THREAD_TASKS];

/// 回復点。**深さごとに 1 つ持つ（S11-2）。**
///
/// **1 つしか無いと、子の遠征に入った時点で親の回復点が上書きされ、
/// 親が戻れなくなる。**
static mut RECOVERIES: [[Recovery; MAX_EXCURSION_DEPTH]; USER_TASK_SLOTS] = [const {
    [const {
        Recovery {
            rsp: 0,
            rbx: 0,
            rbp: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
            resume_rip: 0,
        }
    }; MAX_EXCURSION_DEPTH]
}; USER_TASK_SLOTS];

/// 今使っている回復点の**アドレス**（S11-2）。
///
/// # なぜアドレスを持つのか。**asm に深さを渡さないため**
///
/// `zeikos_enter_ring3` と `zeikos_resume_from_ring3` は、かつて
/// `lea rax, [rip + RECOVERY]` で回復点を直に指していた。**深さで添字を引く形に
/// すると、asm が深さを読んで掛け算をすることになる。**
///
/// **代わりに、どの回復点を使うかを Rust が決めてここへ置く。**
/// asm は `mov rax, [rip + CURRENT_RECOVERY]` で読むだけになる。
/// **例外による終了処理（longjmp）が使うのも同じ値なので、入れ子でも取り違えない。**
static CURRENT_RECOVERY: AtomicU64 = AtomicU64::new(0);

/// Ring 3 へ降りられるタスクの本数（W1-a）。
///
/// # W1-c-1 で 2 にした
///
/// **W1-a の時点ではタスクが 4 本で、Ring 3 へ降りるのは `init` / シェルの系統だけ
/// だった**（デモのワーカー 2 本は降りない。実測。`docs/wayland-inventory.md`）。
/// **W1-c で 2 本を同時に走らせるので、もう 1 本ぶんを持つ**
/// （`task` の `TASK_COUNT` の末尾に足した 1 本と対になる）。
///
/// **W1-c-1 では 2 つ目を誰も使わない**——**スロットを引く入口（`current_excursion_slot`）は、
/// W1-c-3 でタスクから引く形になった後も、W1-c-3c までは必ず 0 を返した。** **W1-c-4 から、
/// `concurrent-test` の構成の足した 1 本だけが 1 を返す。**
/// **大きさだけを変えた段階である**（遠征スタックが 128 KiB 増える。あちらの表）。
///
/// # 契約（境界の定数。2026-09-30）
///
/// - 共通の側は、スロットごとの表（システムコールの状態・ヒープ・開いたファイル・`spawn` の控え）の大きさに使う。
///   スロットの番号は `current_excursion_slot` が返す。
///
/// **2026-12-01 に 4 にした。** シェルの `a | b | c | d` の左の 3 本を、切り離して同時に走らせるためである（Seinas の
/// 壁紙・タスクバー・zeyes-min とコンポジタ）。スロット 0 はメインの系統、1 から 3 が切り離しのタスクである
/// （`crate::task::DETACHED_TASKS`）。本数を変えるのはこの定数だけで、ガードページの名前の表（このモジュールの
/// `EXCURSION_GUARD_NAMES` と `crate::task` の `RING3_GUARD_NAMES`）は、長さが合わないとコンパイルが落ちる。
pub const USER_TASK_SLOTS: usize = 4;

/// 遠征の状態と回復点の置き場（M3a。2026-10-13。`ADR-0085` の決定 2）。
///
/// **スロット（メインの系統と足した 1 本。深さごとに遠征スタックと回復点を持つ）か、池のスレッドのタスク（自分の
/// カーネルスタックが RSP0 の先で、回復点を 1 つ持つ。深さは 1 まで）のどちらかである。** 今のタスクのものは
/// `crate::task::current_excursion_home` が、切り替えで入る側のものは `crate::task::excursion_home_of` が返す。
///
/// **スロットの番号（`current_excursion_slot`）とは別である**——あちらはスレッドでも作った側のプロセスのスロットで、
/// プロセスで共有する表（システムコールの状態・fd の表・ヒープ・マッピングテーブル）を引く。**遠征の状態と回復点はスレッドごと
/// なので、置き場を分けた。** この段（2 段目）では池のタスクは走らないので、既定の起動では必ず `Slot` である。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExcursionHome {
    /// スロット（0 がメインの系統、1 が足した 1 本）。
    Slot(usize),
    /// 池のスレッドのタスク（池の番号）。
    Thread(usize),
}

/// 1 本の遠征が持つ状態のうち、**置き場を分けられるもの**（W1-a）。
///
/// # 「入れ替えるもの」とは分けてある
///
/// **`CURRENT_RECOVERY` と RSP0 はここに無い。** **どちらも「単一の既知の場所」で
/// なければならない**——**前者はアセンブラが `[rip + sym]` で読み**（実測。
/// [`zeikos_enter_ring3`] と [`zeikos_resume_from_ring3`]）、**後者は TSS の
/// 決まった欄である。** **あの 2 つはタスクが値を持ち、切り替えで入れ替える形になる
/// （W1-b）。**
///
/// # W1-a と W1-c-3 は振る舞いを変えない
///
/// **W1-a では [`USER_TASK_SLOTS`] が 1 で、引く先は常に同じ 1 つだった。**
/// **W1-c-3 で引く先をタスクのスロットにし、例外による終了処理の記録もここへ移したが、
/// 既定の起動では常にスロット 0 である**（[`current_excursion_slot`]。**W1-c-4 の `concurrent-test` では
/// 足した 1 本がスロット 1 を引く**）。
/// **変わるのは「どこから引くか」だけで、値も順序も変わらない。**
struct ExcursionState {
    /// 今の遠征の深さ（S11-2）。**0 なら Ring 3 の遠征に入っていない。**
    depth: AtomicUsize,
    /// 今 Ring 3 にいるか（S8-b）。これが false のときの Ring 3 由来の例外は
    /// 「想定外」として終了処理せず halt する。
    ///
    /// # 「遠征中」から「今 Ring 3 にいる」へ広げた（S8-b）
    ///
    /// **かつては遠征の入口で立て、例外による終了処理で降ろすだけだった。** その意味だと
    /// `int 0x80` でカーネルへ入っている間も真のままになる。**カーネルの中にいるのに
    /// 「Ring 3 にいる」と読める状態は、終了処理する対象を4ベクタへ広げる S8-d で危うい。**
    /// そこで Ring 3 とカーネルの境をまたぐたびに上げ下げする。
    ///
    /// 上げ下げする点は3つある。
    ///
    /// - [`run_excursion`] が iretq の直前で立てる
    /// - `exception_entry` が終了処理すると決めた時点で降ろす（[`record_and_fold`] が
    ///   [`leave_user_mode`] を呼び、降ろすのはそちらである）
    /// - `syscall_entry` が入口で降ろし、Ring 3 へ返る直前で立て直す
    ///
    /// # 今のところ振る舞いは変わらない
    ///
    /// **例外による終了処理の判定は「CS.RPL==3」も見る**ので、カーネルの中で起きた例外は
    /// このフラグに関わらず弾かれる。**したがって S8-b は振る舞いを変えない。**
    /// 変えたのは、名前が指すものと実際の状態が一致することである。
    /// **2つの条件が独立に同じことを示す形にしておくと、片方を壊したときに
    /// もう片方が残る**（`Apic::is_spurious` が理由を2つ持つのと同じ形）。
    ///
    /// # 残るウィンドウは2つ、どちらもカーネル側である
    ///
    /// 立ててから iretq するまでと、`syscall_entry` が立て直してから stub が
    /// iretq するまでは、**Ring 0 なのにフラグが真である。** どちらも CS.RPL=0 なので
    /// 例外による終了処理の判定には届かない。ウィンドウを閉じるには asm 側で上げ下げすることになるが、
    /// **判定が既に閉じているものを閉じるために asm を増やさない。**
    ///
    /// **失効条件——ウィンドウが無害なのは判定が CS.RPL を見ているからである。**
    /// **CS.RPL の条件を緩めるなら、この 2 つのウィンドウを閉じることを再検討すること。**
    /// 緩めた瞬間、カーネルの中で起きた例外が終了処理されうる。
    in_ring3: AtomicBool,
    /// 例外による終了処理が実際に起きたか（会計用。遠征後に true になっているはず）。
    folded: AtomicBool,
    /// 中断（Ctrl+C）で遠征を出たか（S12 前の対策、C）。
    ///
    /// **`FOLDED` と分けてある。** あちらは「Ring 3 が例外を起こした」で、
    /// **こちらは「外から止めた」である。** 混ぜると、遠征から戻った側が
    /// **「子が落ちた」と「子を止めた」を区別できない。**
    interrupted: AtomicBool,
    /// 終了処理した例外のベクタ。ハンドラが記録する（W1-c-3 で大域の `FAULT_VECTOR` から移した）。
    fault_vector: AtomicU64,
    /// 終了処理した例外のフォルト RIP。ハンドラが記録する。
    ///
    /// **かつてはここに「予期する RIP」を据え、厳密一致を例外による終了処理の条件にしていた
    /// （M5-e-3 から S8-a まで）。** 判定から外して記録に変えたのは、S8 で終了処理する対象を
    /// 4 ベクタへ広げるためである。**遠征のたびに違う 1 点を予期するのは呼び出し側の
    /// 都合であって、終了処理してよいかの条件ではない。** 呼び出し側が [`fault_rip`] を
    /// 読んで自分の予期と突き合わせる。
    fault_rip: AtomicU64,
    /// フォルト時の RSP（Ring 3 のユーザースタックのはず）。ハンドラが記録する。
    fault_rsp: AtomicU64,
    /// #GP ハンドラ自身の RSP（RSP0 = 遠征専用スタックのはず）。
    handler_rsp: AtomicU64,
    /// フォルト時の CS（Ring 3 由来なら RPL=3）。Ring 3 到達の実証に使う。
    fault_cs: AtomicU64,
    /// フォルト時の CR2（S8-d）。**#PF のときだけ意味を持つ。**
    ///
    /// 他のベクタでは直前の #PF の残骸か未定義の値なので、呼び出し側は
    /// ベクタが 14 のときだけ読むこと。**記録するだけで、ここでは出力しない。**
    fault_cr2: AtomicU64,
    /// フォルトのエラーコード（S8-e）。#PF では P/W/U のビットが「不在」と
    /// 「権限違反」を区別する——**S7 の到達条件 3 の観測はこの区別に依る**
    /// （カーネル VA への触りは P=1・U=1 の権限違反であって、穴ではない）。
    fault_error_code: AtomicU64,
}

impl ExcursionState {
    const fn new() -> Self {
        Self {
            depth: AtomicUsize::new(0),
            in_ring3: AtomicBool::new(false),
            folded: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            fault_vector: AtomicU64::new(0),
            fault_rip: AtomicU64::new(0),
            fault_rsp: AtomicU64::new(0),
            handler_rsp: AtomicU64::new(0),
            fault_cs: AtomicU64::new(0),
            fault_cr2: AtomicU64::new(0),
            fault_error_code: AtomicU64::new(0),
        }
    }
}

/// 遠征の状態、スロットごと（W1-a）。
static EXCURSION_STATE: [ExcursionState; USER_TASK_SLOTS] =
    [const { ExcursionState::new() }; USER_TASK_SLOTS];

/// 遠征の状態、池のスレッドのタスクごと（M3a。[`ExcursionHome::Thread`]）。**`clone` の入口が据え（[`prepare_thread_excursion_state`]）、
/// そのタスクが Ring 3 に居る間、システムコールと例外の入口が読む。**
static THREAD_EXCURSION_STATE: [ExcursionState; crate::task::THREAD_TASKS] =
    [const { ExcursionState::new() }; crate::task::THREAD_TASKS];

/// 池の `index` 本目のタスクを起こす前に、その遠征の状態を据える（M3a。2026-10-14。`ADR-0085` の決定 2）。
///
/// **`depth` は属するプロセスの深さ（親が `clone` を打ったときの [`excursion_depth`]）である**——スレッドのシステムコールが
/// プロセスの表（`crate::process_state`・`crate::syscall` のスロットの表）を親と同じ欄で引くため。**「今 Ring 3 に居る」は
/// 立てておく**——最初の切り替えが復元経路から直に Ring 3 へ落とすので、立てる機会はここしか無い（`run_excursion` が
/// `iretq` の直前で立てるのと同じ役）。畳みと中断と例外の記録は 0 へ戻す。
///
/// # 契約（境界の関数）
///
/// - 呼ぶのは池のタスクを起こす所（`crate::task`）で、BKL の内側、そのタスクが `Ready` になる前である。
pub fn prepare_thread_excursion_state(index: usize, depth: usize) {
    let state = &THREAD_EXCURSION_STATE[index];
    state.depth.store(depth, Ordering::SeqCst);
    state.in_ring3.store(true, Ordering::SeqCst);
    state.folded.store(false, Ordering::SeqCst);
    state.interrupted.store(false, Ordering::SeqCst);
    state.fault_vector.store(0, Ordering::SeqCst);
    state.fault_rip.store(0, Ordering::SeqCst);
    state.fault_rsp.store(0, Ordering::SeqCst);
    state.handler_rsp.store(0, Ordering::SeqCst);
    state.fault_cs.store(0, Ordering::SeqCst);
    state.fault_cr2.store(0, Ordering::SeqCst);
    state.fault_error_code.store(0, Ordering::SeqCst);
}

/// 池の `index` 本目のタスクが、今 Ring 3 に居るか（M3a。2026-10-14）。**偽なら、カーネルの中（システムコールの待ち）で
/// 止まっている。** プロセスの終わりが、終えたスレッドのうちカーネルの中で止まっていた本数を数えるのに読む
/// （`crate::task::finish_threads_of_slot`）。
///
/// # 契約（境界の関数）
///
/// - 読むだけで、何も変えない。範囲外の `index` では止まる。
pub fn thread_task_in_ring3(index: usize) -> bool {
    THREAD_EXCURSION_STATE[index]
        .in_ring3
        .load(Ordering::SeqCst)
}

/// 今のタスクの遠征の状態を引く（W1-a。W1-c-3 でタスクのスロットから引く形にし、M3a で置き場から引く形にした）。
///
/// **引く入口をここ 1 つに絞ってある**（[`current_home`]）。**既定の起動では必ずスロット 0 である**
/// （W1-c-4 の `concurrent-test` では足した 1 本がスロット 1 を引く。池のタスクが自分の置き場を引くのは、`clone` の
/// 入口を入れる段から）。
#[inline(always)]
fn state() -> &'static ExcursionState {
    match current_home() {
        ExcursionHome::Slot(slot) => &EXCURSION_STATE[slot],
        ExcursionHome::Thread(index) => &THREAD_EXCURSION_STATE[index],
    }
}

/// いま載っている回復点のアドレス（W1-b。切り替えが読む）。
///
/// **`CURRENT_RECOVERY` は単一のアドレスでなければならない**（`ADR-0060`）。
/// **切り替えはこれを控えて、入る側の値を載せる。**
///
/// # 契約（境界の関数。2026-09-30）
///
/// - どの CPU からも呼んでよい（アトミックを読むだけ）。何も変えない。
/// - 共通の側で呼ぶのは切り替え（`crate::task::schedule_switch`）で、出る側の値を控えるのに使う。
pub fn current_excursion_recovery() -> u64 {
    CURRENT_RECOVERY.load(Ordering::SeqCst)
}

/// 回復点のアドレスを載せる（W1-b。切り替えが書く）。
///
/// # 呼べる場所を狭めてある（`unsafe` にする代わりに）
///
/// **`pub` だが、呼ぶのは `crate::task::schedule_switch` だけである**
/// （切り替えの割り込み禁止区間）。**遠征の出入りは [`run_excursion`] の中で
/// 直に触る**——あちらは入れ子の控えと戻しを一続きで行う。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 載せる値は 0 か、入る側のタスクのスロットの行の中を指す値である（外を指すと、そのタスクが終了させられた
///   ときに別のタスクの回復点へ跳ぶ。[`excursion_recovery_belongs_to_slot`] で確かめられる）。
pub fn set_current_excursion_recovery(value: u64) {
    CURRENT_RECOVERY.store(value, Ordering::SeqCst);
}

/// 回復点のアドレスが、スロット `slot` の行の中か（W1-c-4）。**0 は「まだ誰も入っていない」である。**
///
/// # なぜアドレスの属する場所で見るのか
///
/// **切り替えの後、asm が longjmp で使うのは `CURRENT_RECOVERY` が指す 1 箇所である。**
/// **入るタスクのスロットの行の外を指していたら、そのタスクが終了させられたときに別のタスクの回復点へ跳ぶ。**
///
/// **「入れ替えで書いた値が載ったか」を見る形にしない**——**同じ代入を 2 度読むだけになる**
/// （`0 と 0 を比べて通る` の種類である。W1-c-3c）。**これは `stacks are mixed` と同じ形の検算で、
/// 入れ替えの実装とは独立な不変条件を見ている。**
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 読むだけの判定で、何も変えない（静的な表の行のアドレスと比べるだけ）。どの CPU からも呼んでよい。
/// - `recovery` が 0 なら `true`、範囲外の `slot` なら `false` を返す。
pub fn excursion_recovery_belongs_to_slot(recovery: u64, slot: usize) -> bool {
    if recovery == 0 {
        return true;
    }
    if slot >= USER_TASK_SLOTS {
        return false;
    }
    // SAFETY: 静的配列の行のアドレスを取るだけで、中身は読まない。
    let row = unsafe { addr_of!(RECOVERIES[slot]) } as u64;
    let size = (core::mem::size_of::<Recovery>() * MAX_EXCURSION_DEPTH) as u64;
    recovery >= row && recovery < row + size
}

/// 回復点のアドレスが、置き場 `home` のものか（M3a。[`excursion_recovery_belongs_to_slot`] を置き場へ広げた）。
/// **0 は「まだ誰も入っていない」である。** スロットなら行の中、池のタスクなら自分の 1 つと同じアドレスかを見る。
///
/// # 契約（境界の関数。2026-10-13）
///
/// - 読むだけの判定で、何も変えない。どの CPU からも呼んでよい。
/// - `recovery` が 0 なら `true`、範囲外の置き場なら `false` を返す。
pub fn excursion_recovery_belongs_to(recovery: u64, home: ExcursionHome) -> bool {
    match home {
        ExcursionHome::Slot(slot) => excursion_recovery_belongs_to_slot(recovery, slot),
        ExcursionHome::Thread(index) => {
            if recovery == 0 {
                return true;
            }
            if index >= crate::task::THREAD_TASKS {
                return false;
            }
            // SAFETY: 静的配列の要素のアドレスを取るだけで、中身は読まない。
            recovery == unsafe { addr_of!(THREAD_RECOVERIES[index]) } as u64
        }
    }
}

/// 今のタスクのスロットの番号（W1-a。W1-c-3 でタスクから引く形にした）。
///
/// **W1-a から W1-c-2 までは定数 0 だった。** **W1-c-3 で `crate::task` から引く。**
/// **既定の起動では必ず 0 である**——**スロット 1 を使う足した 1 本は、`concurrent-test` の構成で
/// だけ走る**（W1-c-4。`task::current_ring3_slot` の doc）。
///
/// **W1-c-1 から `crate::userland` の `SPAWN_*` もこれで引く。** **W1-c-3 で `CURRENT_FILES`・
/// `CURRENT_HEAP`・`SPAWN_QUARANTINE` も加わった**（`ADR-0060` の Addendum）。
///
/// # `#[inline(never)]` にしてある（W1-c-3 で測って決めた）
///
/// **`#[inline(always)]` にすると、呼ぶ箇所ごとにタスクを引く処理が展開され、`dev` では
/// その一時値が呼んだ側のフレームに場所を取った**（実測。`ring3::run_excursion` のフレームが 216 から 328 バイト）。
/// **呼ぶ箇所のフレームには、呼び出しと戻り値だけが残る形にする。**
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 今のタスクから引いたスロットの番号を返すだけで、何も変えない（既定の起動では必ず 0。上の段落）。
/// - 共通の側は、スロットごとの表を引く添字に使う（`crate::syscall`・`crate::userland`・`crate::vfs`・
///   `crate::input`）。
#[inline(never)]
pub(crate) fn current_excursion_slot() -> usize {
    // 破壊テスト (W1-c-4, ring3-slot-always-zero): 足した 1 本にもスロット 0 を返す。**2 本が同じ遠征の
    // 状態とスタックを使う。** **切り替えの検算は入る側のタスクから引く（`task::ring3_slot_of`）ので、
    // こちらだけを壊すと食い違いが出る。**
    #[cfg(feature = "ring3-slot-always-zero")]
    return 0;
    #[cfg(not(feature = "ring3-slot-always-zero"))]
    crate::task::current_ring3_slot()
}

/// 今のタスクの、遠征の状態と回復点の置き場（M3a。[`ExcursionHome`]）。
///
/// **`#[inline(never)]` にしてある**——[`current_excursion_slot`] と同じ理由で、呼ぶ箇所のフレームに一時値を
/// 置かない。
#[inline(never)]
fn current_home() -> ExcursionHome {
    // 破壊テスト (W1-c-4, ring3-slot-always-zero): 置き場も、足した 1 本にスロット 0 を返す。**`state()` と
    // 遠征スタックの引き方が、[`current_excursion_slot`] と同じ壊れ方をする**（この破壊テストの形を、置き場を分ける前の
    // まま保つため）。
    #[cfg(feature = "ring3-slot-always-zero")]
    return ExcursionHome::Slot(0);
    #[cfg(not(feature = "ring3-slot-always-zero"))]
    crate::task::current_excursion_home()
}

/// 池のスレッドのタスクから遠征を始めようとした（M3a）。**止める。**
///
/// **スレッドのタスクは遠征を始めない**——自分のカーネルスタックが RSP0 の先で、`clone` の入口は初期の文脈で Ring 3 へ
/// 入る（`ADR-0085` の決定 2）。
#[inline(never)]
#[cold]
fn report_excursion_from_thread_task(index: usize) -> ! {
    panic!(
        "ring3: thread task {index} tried to start an excursion; a thread task enters Ring 3 from \
         its initial context, not through run_excursion (M3a)"
    );
}

// **例外による終了処理の記録（`FAULT_*` と `HANDLER_RSP`）は W1-c-3 で [`ExcursionState`] へ移した。**
// **2 本が同時に走ると、片方の終了処理がもう片方の記録を上書きするためである。**

extern "C" {
    /// 偽フレームを積んで Ring 3 へ iretq する（setjmp 相当を内包）。例外による終了処理で
    /// 戻ってくると、あたかも通常に return したように呼び出し元へ戻る。
    ///
    /// **飛び先と Ring 3 のスタック上端は引数で受け取る**（S9-a）。RDI が
    /// `user_rip`、RSI が `user_stack_top` である（System V の第 1・第 2 引数）。
    fn zeikos_enter_ring3(user_rip: u64, user_stack_top: u64);
    /// `RECOVERY` から RSP と callee-saved を復元し、復帰 RIP へ飛ぶ
    /// （longjmp 相当）。戻らない。
    fn zeikos_resume_from_ring3() -> !;
}

// 遠征の遷移ルーチン（setjmp + iretq）。
//
// RECOVERY へ callee-saved と RSP、復帰ラベルを保存してから、iretq 偽フレームを
// 積んで Ring 3 へ落ちる。復帰ラベルへは例外による終了処理（zeikos_resume_from_ring3）だけが
// 飛んでくる。そこで ret すると呼び出し元へ戻る。
core::arch::global_asm!(
    ".section .text",
    ".p2align 4",
    ".globl zeikos_enter_ring3",
    "zeikos_enter_ring3:",
    // setjmp 相当: callee-saved と RSP、復帰 RIP を保存する。
    // **回復点は深さごとに違う**ので、アドレスを Rust が置いた場所から読む（S11-2）。
    "  mov rax, [rip + {recovery_ptr}]",
    "  mov [rax + 0], rsp",
    "  mov [rax + 8], rbx",
    "  mov [rax + 16], rbp",
    "  mov [rax + 24], r12",
    "  mov [rax + 32], r13",
    "  mov [rax + 40], r14",
    "  mov [rax + 48], r15",
    "  lea rcx, [rip + 3f]",
    "  mov [rax + 56], rcx",
    // iretq 偽フレームを積む。pop 順は RIP,CS,RFLAGS,RSP,SS なので、push は
    // 逆順（SS を先＝高位、RIP を最後＝低位）。セレクタと RFLAGS は定数なので
    // mov 経由で積む。**飛び先とユーザー RSP は引数で受け取る**（RDI/RSI）。
    // 上の setjmp 相当が使うのは rax と rcx だけなので、RDI/RSI はここまで生きている。
    "  mov rax, {ss}",
    "  push rax",
    "  push rsi",
    "  mov rax, {rflags}",
    "  push rax",
    "  mov rax, {cs}",
    "  push rax",
    "  push rdi",
    "  iretq",
    // 復帰点（例外による終了処理だけがここへ来る。RSP と callee-saved は longjmp が復元済み）。
    "3:",
    "  ret",
    recovery_ptr = sym CURRENT_RECOVERY,
    ss = const gdt::USER_DATA_SELECTOR.bits() as u64,
    cs = const gdt::USER_CODE_SELECTOR.bits() as u64,
    rflags = const 0x202u64,
);

// 例外による終了処理（longjmp）。RECOVERY から RSP と callee-saved を復元し、復帰 RIP へ飛ぶ。
core::arch::global_asm!(
    ".section .text",
    ".p2align 4",
    ".globl zeikos_resume_from_ring3",
    "zeikos_resume_from_ring3:",
    // **入った遠征と同じ回復点へ戻る**（S11-2）。
    "  mov rax, [rip + {recovery_ptr}]",
    "  mov rsp, [rax + 0]",
    "  mov rbx, [rax + 8]",
    "  mov rbp, [rax + 16]",
    "  mov r12, [rax + 24]",
    "  mov r13, [rax + 32]",
    "  mov r14, [rax + 40]",
    "  mov r15, [rax + 48]",
    "  mov rcx, [rax + 56]",
    "  jmp rcx",
    recovery_ptr = sym CURRENT_RECOVERY,
);

/// 遠征専用カーネルスタックの (下端, 上端)。RSP0 とハンドラ RSP の照合に使う。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 読むだけで、何も変えない（今いちばん内側の遠征のスタックで、遠征に入っていなければ深さ 0 のもの）。
pub fn excursion_stack_range() -> (u64, u64) {
    // **今いちばん内側の遠征のスタック。** 遠征に入っていなければ深さ 0 のもの
    // （かつての唯一のスタックと同じ）である。
    excursion_stack_range_at(state().depth.load(Ordering::SeqCst).saturating_sub(1))
}

/// 深さ `depth` の遠征スタックの (下端, 上端)（S11-2）。
///
/// 範囲外の `depth` では止まる（[`excursion_stack_range_of`] が止める。W1-c-3c までは深さ 0 のものを返していた）。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 読むだけで、何も変えない。範囲外の深さでは止まる（[`excursion_stack_range_of`] が止める）。
#[inline(always)]
pub fn excursion_stack_range_at(depth: usize) -> (u64, u64) {
    excursion_stack_range_for(current_home(), depth)
}

/// 置き場 `home` の、深さ `depth` の、カーネル入場のスタックの (下端, 上端)（M3a）。
///
/// **スロットなら、その深さの遠征スタックである**（[`excursion_stack_range_of`]）。**池のスレッドのタスクなら、深さに
/// 依らず自分のカーネルスタックである**——スレッドの深さは、属するプロセスの深さ（親が `clone` を打ったときの深さ）で、
/// プロセスの表を同じ欄で引くために持つ。スレッドは入れ子の遠征を持たず、スタックは 1 本である（2026-10-14 に
/// 「深さは 0 だけ」から直した。`Task::excursion_depth` と `ExcursionState::depth` を同じ値にするため）。**切り替えが、
/// 入る側のタスクの置き場で引く。**
///
/// # 契約（境界の関数。2026-10-13）
///
/// - 読むだけで、何も変えない。範囲外の置き場と深さでは止まる（黙って別のスタックを返さない）。
pub fn excursion_stack_range_for(home: ExcursionHome, depth: usize) -> (u64, u64) {
    match home {
        ExcursionHome::Slot(slot) => excursion_stack_range_of(slot, depth),
        ExcursionHome::Thread(index) => {
            if index >= crate::task::THREAD_TASKS || depth >= MAX_EXCURSION_DEPTH {
                report_thread_excursion_index_out_of_range(index, depth);
            }
            crate::task::thread_task_stack_range(index)
        }
    }
}

/// 池のタスクの添字か深さが範囲の外だった（M3a）。**止める。**
#[inline(never)]
#[cold]
fn report_thread_excursion_index_out_of_range(index: usize, depth: usize) -> ! {
    panic!(
        "ring3: thread task {index} / depth {depth} is out of range (THREAD_TASKS = {}, MAX_EXCURSION_DEPTH = \
         {MAX_EXCURSION_DEPTH}; a thread task has one kernel stack whatever the depth of its process)",
        crate::task::THREAD_TASKS
    );
}

/// スロット `slot` の、深さ `depth` の遠征スタックの (下端, 上端)（W1-c-3）。
///
/// **切り替えが使う**——**見たいのは入る側のタスクのスロットで、今のタスクのスロットではない。**
/// 範囲外の `slot` と `depth` では止まる（W1-c-3c。それまでは 0 のものを返していた）。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 読むだけで、何も変えない（静的な表の要素のアドレスを返す）。
/// - 範囲外の `slot` と `depth` では止まる（黙って別のスタックを返さない）。
pub fn excursion_stack_range_of(slot: usize, depth: usize) -> (u64, u64) {
    // **範囲外は止める（W1-c-3c）。** **以前は 0 のものを返していた**——**間違った添字が来ると、
    // スロット 0 の深さ 0（シェルのスタック）と重なっても誰も言わなかった**
    // （`docs/wayland-inventory.md` の「W1-c-4 で一斉に発火するもの」の #10）。
    if slot >= USER_TASK_SLOTS || depth >= MAX_EXCURSION_DEPTH {
        report_excursion_index_out_of_range(slot, depth);
    }
    let bottom = excursion_guard_page_of(slot, depth) + EXCURSION_GUARD_SIZE as u64;
    (bottom, bottom + EXCURSION_STACK_SIZE as u64)
}

/// スロット `slot` の、深さ `depth` の遠征スタックの、ガードページの先頭（スタックの本体は、この 1 ページ上から）。
///
/// **呼ぶ側が、添字を範囲の中にしてあること**（[`excursion_stack_range_of`] が確かめてから呼ぶ。張る側は、範囲を
/// 回る）。
fn excursion_guard_page_of(slot: usize, depth: usize) -> u64 {
    // SAFETY: 静的配列の要素のアドレスを取るだけで、中身は読まない。
    (unsafe { addr_of!(EXCURSION_STACKS[slot][depth]) }) as u64
}

/// 張るガードページの、ログに出す名前（スロットと深さごと）。
const EXCURSION_GUARD_NAMES: [[&str; MAX_EXCURSION_DEPTH]; USER_TASK_SLOTS] = [
    [
        "the guard page of the depth-0 excursion stack of slot 0",
        "the guard page of the depth-1 excursion stack of slot 0",
    ],
    [
        "the guard page of the depth-0 excursion stack of slot 1",
        "the guard page of the depth-1 excursion stack of slot 1",
    ],
    [
        "the guard page of the depth-0 excursion stack of slot 2",
        "the guard page of the depth-1 excursion stack of slot 2",
    ],
    [
        "the guard page of the depth-0 excursion stack of slot 3",
        "the guard page of the depth-1 excursion stack of slot 3",
    ],
];

/// 遠征スタックの全部（スロット × 深さ）の下の 1 ページを外し、ガードページにする（2026-10-06）。
///
/// **手順は [`crate::arch::x86_64::stack::install_guard_page`] が持つ**——粒度を確かめ、2 MiB なら分け、外した後に
/// 訳せないことを確かめ、名前を表に控える。ここは、スロット × 深さの本数（2026-12-01 から 8 本）を順に渡すだけである。
///
/// # 契約（境界の関数。2026-10-06）
///
/// - 今の根のページテーブルで、遠征スタックの下の 1 ページずつを外す。外したページは、ページの権限の一覧と、
///   ガードページの表に入る。
/// - 外した後、全部が、マップされておらず、自分の名前で控えられていることを読んで確かめる。欠けていれば止まる。
/// - 呼ぶのは、起動の経路で、最初の遠征より前である（`kernel_main`）。
///
/// # Safety
///
/// 自前のページテーブルへ切り替え済みで、まだどの遠征スタックも使っていないこと。起動時の単一の文脈から、1 度だけ
/// 呼ぶこと。以後、外したページへ正規のアクセスは無い（スタックの本体は、その 1 ページ上から始まる）。
pub unsafe fn install_excursion_guard_pages(
    allocator: &mut crate::frame_allocator::FrameAllocator,
    log: &mut dyn FnMut(core::fmt::Arguments),
) {
    // 破壊テスト (2026-10-06, excursion-guard-skip-test): ガードページを張らない（以前の形）。**下の確かめが、
    // マップされたままのページを名指しして止まる。**
    let names_to_install: &[[&str; MAX_EXCURSION_DEPTH]] =
        if cfg!(feature = "excursion-guard-skip-test") {
            &[]
        } else {
            &EXCURSION_GUARD_NAMES
        };
    for (slot, names) in names_to_install.iter().enumerate() {
        for (depth, name) in names.iter().enumerate() {
            let page = excursion_guard_page_of(slot, depth);
            let guard = common::addr::VirtAddr::new(page).expect("a .bss address is canonical");
            // SAFETY: 呼び出し元の契約のとおり、自前のページテーブルの上で、このスタックはまだ使われていない。
            // `page` は、`align(4096)` の要素の先頭の 1 ページ（`guard` の欄）で、スタックの本体と重ならない。
            unsafe {
                crate::arch::x86_64::stack::install_guard_page(
                    guard,
                    crate::arch::x86_64::stack::GuardedStack::Excursion {
                        slot: slot as u8,
                        depth: depth as u8,
                    },
                    allocator,
                    "ring3",
                    name,
                    log,
                );
            }
        }
    }
    // **張った後に、実際の状態を読んで確かめる**（張った側の主張を根拠にしない）。
    // SAFETY: 呼び出し元の契約のとおり、自前のページテーブルの上である。読むだけである。
    unsafe { verify_excursion_guard_pages(log) };
}

/// 深さ `depth` の遠征スタックを既知のバイトで埋める（S11-5）。
///
/// **これから使うスタックを埋めるのであって、今乗っているスタックではない。**
/// 深さ `d` の [`run_excursion`] は深さ `d-1` のスタック（または メインのカーネルスタック）の
/// 上で走るので、**自分の足元を消すことにはならない。**
///
/// # Safety
///
/// `depth` が [`MAX_EXCURSION_DEPTH`] 未満で、そのスタックが今使われていないこと。
unsafe fn fill_excursion_stack(depth: usize) {
    // **範囲外は止める（W1-c-3c）。** **以前は黙って何もしなかった。**
    if depth >= MAX_EXCURSION_DEPTH {
        report_excursion_index_out_of_range(current_excursion_slot(), depth);
    }
    // **埋めるのは、スタックの本体だけである**（下のガードページはマップされていない。触ると落ちる）。
    let (bottom, _) = excursion_stack_range_at(depth);
    // SAFETY: 呼び出し元契約により、このスタックは今誰も使っていない。`bottom` から `EXCURSION_STACK_SIZE`
    // バイトは、静的な配列の要素の、本体の欄である。
    unsafe {
        core::ptr::write_bytes(
            bottom as *mut u8,
            EXCURSION_STACK_FILL,
            EXCURSION_STACK_SIZE,
        );
    }
}

/// 深さ `depth` の遠征スタックで、実際に触られた最大バイト数（S11-5）。
///
/// **下から走査して、埋めた値でなくなる最初の位置を探す。**
/// そこから上端までが使われた量である。
///
/// **`fill_excursion_stack` を通っていないスタックについては意味を持たない**
/// （埋めていないので、走査は 0 バイト目で止まる）。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 遠征スタックの目印を底から読むだけで、何も変えない。範囲外の深さでは止まる。
pub fn excursion_stack_high_water(depth: usize) -> usize {
    // **範囲外は止める（W1-c-3c）。** **以前は 0 を返していた**——**「0 バイト使った」と
    // 読める値を、使っていない添字について出していた。**
    if depth >= MAX_EXCURSION_DEPTH {
        report_excursion_index_out_of_range(current_excursion_slot(), depth);
    }
    // **読むのは、スタックの本体だけである**（下のガードページはマップされていない）。
    let stack = excursion_stack_range_at(depth).0 as *const u8;
    for offset in 0..EXCURSION_STACK_SIZE {
        // SAFETY: 読み取りのみ。添字は上で範囲内にしてあり、`offset` は本体の欄の中である。
        if unsafe { stack.add(offset).read_volatile() } != EXCURSION_STACK_FILL {
            return EXCURSION_STACK_SIZE - offset;
        }
    }
    0
}

/// 遠征スタック 1 本の容量（判定行に出す。S11-5）。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 決まった大きさを返すだけで、何も変えない。判定の行に出す（`crate::userland`）。
pub fn excursion_stack_capacity() -> usize {
    EXCURSION_STACK_SIZE
}

/// 遠征スタックの使用量が、これを越えたら止まる線（バイト。容量の 4 分の 3。2026-10-06）。
///
/// # 線の意味は、ガードページが入って変わった
///
/// **以前は容量の半分だった。** そのころ、このスタックにはガードページが無く、あふれは静かに下の静的な領域を
/// 書いた。半分の線は、「ガードページを張るか、容量を上げるかを、ここで決める」ための合図だった（S11-6。実際に
/// 余りが 264 バイトまで来て、張ることに決めた。経緯は `ADR-0079`）。
///
/// **今は、あふれた瞬間にガードページが止める。** この線は、その手前で「余りが減った」と知らせる役である。
/// 4 分の 3 にしたのは、実測の最大（約 32.5 KiB。容量の半分）から 16 KiB ほどの伸びしろを残し、線を越えても
/// まだ 16 KiB 残るからである。
const EXCURSION_STACK_BUDGET: usize = EXCURSION_STACK_SIZE / 4 * 3;

/// 止まる線（`EXCURSION_STACK_BUDGET`。判定の行に出す）。
///
/// # 契約（境界の関数。2026-10-06）
///
/// - 決まった大きさを返すだけで、何も変えない。
pub fn excursion_stack_budget() -> usize {
    EXCURSION_STACK_BUDGET
}

/// 深さ `depth` の遠征スタックの使用量が、止まる線（`EXCURSION_STACK_BUDGET`）を越えていないか（S11-6）。
///
/// # 越えたら止める
///
/// **まだ壊れていない。** それでも止めるのは、**越えた状態で先へ進むと、
/// 次に何かを足した人が「前から越えていた」ものとして扱うからである。**
/// **線は、越えた時点で判断を求めるためにある**（載せる側の枠を減らすか、容量を測って上げるか）。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 読むだけの判定で、何も変えない。偽なら、呼んだ側（`crate::userland`）が止まる。
pub fn excursion_stack_within_budget(depth: usize) -> bool {
    excursion_stack_high_water(depth) <= EXCURSION_STACK_BUDGET
}

/// 遠征スタックの下のガードページが、4 本とも、マップされておらず、自分の名前で控えられていることを確かめる。
///
/// **張った側の主張ではなく、今のページテーブルと控えの表を読んで確かめる。** 1 本でも欠けていれば、名指しして
/// 止まる——欠けたまま進むと、あふれが黙って下を書くか、止まっても、どのスタックかが出ない。
///
/// # Safety
///
/// 自前のページテーブルへ切り替え済みであること（今の根の配下を、直接のマッピングから読む。読むだけである）。
unsafe fn verify_excursion_guard_pages(log: &mut dyn FnMut(core::fmt::Arguments)) {
    use crate::arch::x86_64::paging::active::ActivePageTable;
    use crate::arch::x86_64::stack::{guarded_stack_at, GuardedStack};

    // SAFETY: 呼び出し元の契約のとおり、CR3 は自前のテーブルを指し、配下は直接のマッピングから読める。
    let table = unsafe { ActivePageTable::current(common::addr::direct_map()) };
    let (mut unmapped, mut recorded) = (0usize, 0usize);
    let mut first_bad = None;
    for slot in 0..USER_TASK_SLOTS {
        for depth in 0..MAX_EXCURSION_DEPTH {
            let page = excursion_guard_page_of(slot, depth);
            let own = GuardedStack::Excursion {
                slot: slot as u8,
                depth: depth as u8,
            };
            let is_unmapped = common::addr::VirtAddr::new(page)
                .is_some_and(|virt| matches!(table.translate(virt), Ok(None)));
            let is_recorded = guarded_stack_at(page) == Some((page, own));
            unmapped += usize::from(is_unmapped);
            recorded += usize::from(is_recorded);
            if !(is_unmapped && is_recorded) && first_bad.is_none() {
                first_bad = Some((page, own, is_unmapped, is_recorded));
            }
        }
    }
    let all = USER_TASK_SLOTS * MAX_EXCURSION_DEPTH;
    log(format_args!(
        "ring3: of the {all} excursion stacks, {unmapped} have an unmapped guard page below them \
         and {recorded} have it recorded under their own name [read back from the live table]"
    ));
    if let Some((page, own, is_unmapped, is_recorded)) = first_bad {
        panic!(
            "ring3: the guard page {page:#x} below {own}: unmapped={is_unmapped}, recorded under \
             its own name={is_recorded}; an overflow of that stack would not be caught, or would \
             not be named"
        );
    }
}

/// 遠征スタックの破壊テストが、システムコールの入口で働く所（2026-10-06）。**遠征スタックの上で呼ばれる。**
///
/// `is_write` は、今の呼び出しが `write` かどうかである（読み込んだプログラムが必ず 1 度は呼ぶので、目印にする）。
///
/// - `excursion-overflow-depth0-test` / `excursion-overflow-depth1-test`: その深さの遠征スタックの上で、戻らない再帰で
///   スタックをあふれさせる。**ガードページに当たり、ページフォルトのハンドラが、遠征スタックの名前を出して止まる。**
/// - `excursion-budget-test`: 深さ 0 の遠征スタックを、止まる線を越える深さまで使ってから戻る。**あふれはしない。**
///   プログラムが終わった後の、使用量の判定が止める。
#[cfg(any(
    feature = "excursion-overflow-depth0-test",
    feature = "excursion-overflow-depth1-test",
    feature = "excursion-budget-test"
))]
pub fn excursion_stack_sabotage_at_system_call(is_write: bool) {
    let depth = state().depth.load(Ordering::SeqCst);
    if !is_write || depth == 0 {
        return;
    }
    let index = depth - 1;
    let (bottom, top) = excursion_stack_range_at(index);
    let overflow_at = if cfg!(feature = "excursion-overflow-depth0-test") {
        Some(0)
    } else if cfg!(feature = "excursion-overflow-depth1-test") {
        Some(1)
    } else {
        None
    };
    if overflow_at == Some(index) {
        // **予告の行は出さない**（ここからロガーへ届く道が無い）。止まったときの名指しの行が、どのスタックかを言う。
        let sink = use_excursion_stack_down_to(0, 0);
        panic!(
            "excursion-overflow-test: the recursion on the depth-{index} excursion stack \
             ({bottom:#x}..{top:#x}) returned ({sink:#x}); the guard page did not fire"
        );
    }
    if cfg!(feature = "excursion-budget-test") && index == 0 {
        // 止まる線より 2 KiB 深い所まで使う（線は上端から数える）。
        let floor = top - EXCURSION_STACK_BUDGET as u64 - 2048;
        let _ = use_excursion_stack_down_to(0, floor);
    }
}

/// スタックを、`floor` のアドレスより下に届くまで、再帰で使う。**`floor` が 0 なら戻らない**（あふれるまで下がる）。
///
/// 各段が 256 バイトのローカルを積み、volatile で読み書きして、最適化に消されないようにする。
#[cfg(any(
    feature = "excursion-overflow-depth0-test",
    feature = "excursion-overflow-depth1-test",
    feature = "excursion-budget-test"
))]
#[inline(never)]
fn use_excursion_stack_down_to(step: u64, floor: u64) -> u64 {
    let mut frame = [step; 32];
    // SAFETY: `frame` はこの関数の局所の配列で、その要素を volatile で読み書きするだけである（末尾呼び出しの
    // 最適化と、使わないコードの除去を防いで、実際に枠を積むため）。
    unsafe { core::ptr::write_volatile(&mut frame[0], step) };
    if (frame.as_ptr() as u64) <= floor {
        // SAFETY: 同上。
        return unsafe { core::ptr::read_volatile(&frame[0]) };
    }
    let deeper = use_excursion_stack_down_to(step.wrapping_add(1), floor);
    // SAFETY: 同上。戻り値とローカルの両方を使い、再帰を末尾の呼び出しにさせない。
    deeper.wrapping_add(unsafe { core::ptr::read_volatile(&frame[31]) })
}

/// 今の遠征の深さ（S11-2）。**0 なら遠征に入っていない。**
///
/// **入れ子で呼ぶ側は、これで上限を確かめてから [`run_excursion`] を呼ぶ。**
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 今の遠征の深さを読むだけで、何も変えない（0 なら遠征に入っていない）。
/// - 共通の側は、遠征に入る前に [`MAX_EXCURSION_DEPTH`] と比べる。
pub fn excursion_depth() -> usize {
    state().depth.load(Ordering::SeqCst)
}

/// Ring 3 へ 1 回遠征する。戻ってきたら（例外による終了処理で）会計を返す。
///
/// RSP0 を遠征専用スタックへ据え、遠征フラグを立て、iretq で Ring 3 へ落ちる。
/// Ring 3 が起こした例外を `exception_entry` が終了処理し、ここへ戻る。戻ったら RSP0 を
/// メインの上端へ戻す。
///
/// # 飛び先は呼び出し側が渡す（S9-a）
///
/// **`user_rip` と `user_stack_top` は引数である。** かつては `global_asm!` が
/// [`USER_CODE_VIRT`] と [`USER_STACK_TOP`] を `const` で埋めており、遠征は 1 か所へ
/// しか落ちられなかった。**ELF から読み込んだプログラムの入口へ落ちるには、
/// 飛び先を実行時に決められる必要がある。**
///
/// **この段階では振る舞いを変えていない。** 呼び出し側は 4 か所とも従来と同じ
/// [`USER_CODE_VIRT`] と [`USER_STACK_TOP`] を渡す。変えたのは、値が固定である
/// ことをやめた点だけである。
///
/// **どこで終了させられたかは呼び出し側が主張する。** [`folded`]・[`excursion_fault_number`]・
/// [`fault_rip`] を読み、自分が置いた命令の位置と突き合わせること。この関数は
/// 突き合わせない（遠征ごとに予期する位置が違い、それは呼び出し側の知識である）。
///
/// # ユーザーポインタのウィンドウは引数である（S9-b-3-2b）
///
/// **遠征ごとに、その間だけ有効なユーザー VA の範囲が違う。** 起動時の検証は
/// 本番の空間のユーザーサブツリーを使い、ユーザープログラムは自分の空間の
/// サブツリーを使う。**遠征に入らないと Ring 3 は動かないので、ここで据えれば
/// 「ウィンドウを据えずにシステムコールが来る」形は作れない。**
///
/// 戻すのはこの関数である。**例外による終了処理で戻っても `exit` で戻っても同じ位置を通る。**
///
/// # AP をここへ通すときに、先に片づけるものがある（S11 の締めで移した）
///
/// **今この関数を呼ぶのは BSP だけである。** AP は
/// [`crate::smp`] の定常ループを回すだけで、Ring 3 へ入らない。
/// **この性質を根拠にしている記述が 2 つあるので、AP をここへ通す経路を
/// 作るときは、両方を先に読むこと。**
///
/// - **`ADR-0023` の S11-11 の Addendum。** 例外経路が BKL を取らない根拠が、
///   **「畳みが戻った先で触るものは per-CPU か、自前の排他を持つものだけである」**
///   に置き換わっている。**その「per-CPU」の側**（この関数の末尾が書く
///   `ExcursionState::depth`・`CURRENT_RECOVERY`・RSP0・ユーザーウィンドウ）は、
///   **書く者が常に 1 つであること**に依っている。**AP が入ると 2 つになる。**
/// - **`ADR-0027` の S8 の Addendum と `docs/roadmap.md` の S7 の到達条件 5**
///   （`AddressSpace` を破棄した後に、古い TLB でそこへ触れないことの直接の観測）。
///   **あれは「破棄した空間を別のコアがまだ見ている」状態を要求する。**
///   単一コアでは作れない——**破棄は CR3 の載せ替えを伴い、載せ替えは非グローバルの
///   TLB を全部落とす**（G ビットは立てておらず、起動時に検査している）。
///   **AP がユーザー空間でタスクを走らせるようになって初めて構成できる。**
///   **その段階で、あの到達条件を果たすこと。**
///
/// **条件をここへ置いたのは、段階の名前で書くと発火しないからである。**
/// あの到達条件は S7 から S8・S9・S11 へ段階の名前で持ち越され、**どの段階でも
/// 構成できないまま 4 回渡った**（`docs/coding-standards.md` の
/// 「段を閉じるときは、その段の名前で全 docs を grep する」が、
/// 段階の名前で書いた条件について同じ形を 7 件記録している）。
/// **Ring 3 への入口は 1 つなので、ここに書けば通る者が必ず読む。**
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 1 回の遠征を走らせ、終了処理か `exit` で戻ってくる。戻った後の会計は [`excursion_interrupted`]・
///   [`excursion_fault_number`] などで読む。
/// - 呼ぶのは、プログラムを走らせる所（`crate::userland`）と、起動の確かめ（`main.rs`）である。今は BSP だけが
///   呼ぶ（上の節）。
/// - 深さが [`MAX_EXCURSION_DEPTH`] に達しているときに呼ぶと止まる（呼ぶ側が [`excursion_depth`] で確かめる）。
///
/// # Safety
///
/// 呼び出し前に、`user_rip` と `user_stack_top` が `PML4` のユーザーサブツリーに
/// U=1 でマップされており、`user_rip` に置いた命令列が必ずフォルトすること。
/// `user_stack_top` は 1 ページ内の上端で、Ring 3 が push できること。
/// `main_rsp0_top` が呼び出し元（メイン）のカーネルスタック上端で、遠征後に
/// RSP0 をそこへ戻せること。起動時の単一実行文脈から呼ぶこと。
pub unsafe fn run_excursion(
    main_rsp0_top: u64,
    user_rip: u64,
    user_stack_top: u64,
    user_window: (u64, u64),
) {
    // **今のタスクの遠征の状態を 1 回だけ引く（W1-c-3）。** **引く箇所ごとに `state()` を
    // 呼ぶと、`dev` では呼んだ箇所の数だけ一時値がフレームを広げた**（実測。この関数のフレームが
    // 216 から 840 バイトになり、遠征スタックの高水位が動いた。`docs/coding-standards.md`
    // の「アドレス以外が動いたら」）。**この関数のフレームは、子が走っている間ずっと載っている。**
    let state = state();
    // **池のスレッドのタスクからは始めない（M3a）**——スレッドは自分のカーネルスタックの上に居て、遠征スタックも
    // 深さごとの回復点も持たない。
    if let ExcursionHome::Thread(index) = current_home() {
        report_excursion_from_thread_task(index);
    }
    // **この遠征の深さ（S11-2）。** 呼び出し側が [`excursion_depth`] で上限を確かめている。
    let depth = state.depth.load(Ordering::SeqCst);
    // **契約が破れていたら止める（W1-c-3c）。** **以前は回復点の添字を `depth.min(上限 - 1)` へ
    // 丸めていた**——**上限を越えて呼ばれると、親の回復点を黙って上書きした。**
    if depth >= MAX_EXCURSION_DEPTH {
        report_excursion_index_out_of_range(current_excursion_slot(), depth);
    }
    // **戻す RSP0 が 0 なら止める（W1-c-3c）。** **0 のまま遠征から戻ると、次に Ring 3 から
    // カーネルへ入るとき RSP0=0 の上に積む。** **W1-b でメインのタスクの `kernel_entry_stack_top` を 0 のまま
    // 残した形の、Ring 3 へ降りる側の関所である**（`docs/wayland-inventory.md` の #2）。
    if main_rsp0_top == 0 {
        report_zero_rsp0_at_excursion_entry();
    }
    let (_, excursion_top) = excursion_stack_range_at(depth);

    // **この深さの回復点を据える。** 戻すのはこの関数の末尾である。
    // SAFETY: 静的配列の要素のアドレスを取るだけである。深さは上限未満（契約）。
    let slot = unsafe { addr_of_mut!(RECOVERIES[current_excursion_slot()][depth]) } as u64;
    let previous_recovery = CURRENT_RECOVERY.swap(slot, Ordering::SeqCst);
    state.depth.store(depth + 1, Ordering::SeqCst);

    // **この遠征の間、ユーザーポインタとして受理する範囲を据える（S9-b-3-2b）。**
    // 戻すのは例外による終了処理でも `exit` でも同じ位置（下の longjmp から戻った先）である。
    let previous_window = crate::syscall::set_user_window(user_window.0, user_window.1);

    state.folded.store(false, Ordering::SeqCst);
    // **中断の記録も戻す（S12 前の対策、C）。** 戻さないと、前の遠征を
    // 止めたことが次の遠征の判定行に出る（`FAULT_CS` を戻していなかった
    // S9-b-3-1 とまったく同じ形である）。
    state.interrupted.store(false, Ordering::SeqCst);
    state.fault_rsp.store(0, Ordering::SeqCst);
    state.handler_rsp.store(0, Ordering::SeqCst);
    state.fault_vector.store(0, Ordering::SeqCst);
    state.fault_rip.store(0, Ordering::SeqCst);
    // **CS も戻す（S9-b-3-1）。** 戻していなかったので、例外による終了処理を経ずに戻った遠征の
    // 判定行に**前の遠征の CS が出た。** 例外による終了処理で戻る遠征しか無かった間は誰も
    // 読まなかったが、`exit` で戻る経路ができて読まれるようになった。
    state.fault_cs.store(0, Ordering::SeqCst);
    state.fault_cr2.store(0, Ordering::SeqCst);
    state.fault_error_code.store(0, Ordering::SeqCst);

    // **使う前に既知のバイトで埋める（S11-5）。** 戻ってから走査して、
    // **実際に使った量と、見張り区間が無傷かを測る。**
    // **ガードページが無いスタックなので、溢れは静かに起きる**——
    // 実測で `EXCURSION_DEPTH` を壊した（`docs/troubleshooting.md`）。
    // SAFETY: このスタックはこれから使うもので、今は誰も乗っていない。
    unsafe { fill_excursion_stack(depth) };

    // **ここから `iretq` までを割り込み禁止にする（W1-c-3b）。**
    //
    // **下で TSS の RSP0 とタスクの欄（RSP0・深さ）を据えるが、据えてから `iretq` するまでは
    // カーネルスタックの上を走る。** **その間に切り替わると、欄は「遠征中」を示すのに
    // 保存 RSP はカーネルスタックに在り、戻ってくるときに TSS へ古い値を載せる。**
    // **深さ 0 の最初の遠征は IF=1 でここへ来る**（`init` が `sti` の後に最初に起動する 1 本）。
    //
    // **`InterruptGuard` は使えない。** **Ring 3 に居る間ずっと入れ子の深さが 1 のまま残り、
    // `on_timer_tick` が切り替えなくなる**——**目的そのものを壊す**（`ADR-0060` の W1-c-3 の Addendum）。
    // **IF を戻すのは `iretq` が積んだ RFLAGS（`0x202`。IF=1）である。**
    //
    // **埋める（`fill_excursion_stack`。64 KiB）より後に置く**——**長い書き込みを
    // 割り込み禁止の区間へ入れない。**
    // SAFETY: 割り込みを止めるだけで、メモリには触らない。この後で割り込みを許すのは
    // `zeikos_enter_ring3` の `iretq` だけで、そこまでに眠る処理もロックを取る処理も無い。
    unsafe { common::arch::x86_64::cpu::disable_interrupts() };

    // RSP0 を遠征専用スタックへ据える。#GP はここへ切り替わる。
    // 破壊テスト (M5-e-4, drop-rsp0): 据えない。#GP がメインのスタックへ切り替わり、
    // handler_in_excursion が false になって検出される（M5-d の task-switch-drop-rsp0 は
    // schedule_switch 側で別物）。
    #[cfg(not(feature = "ring3-test-drop-rsp0"))]
    // SAFETY: excursion_top は静的な遠征スタックの上端。単一実行文脈。
    unsafe {
        gdt::set_active_kernel_entry_stack_top(excursion_top);
    }
    // **タスクの欄にも残す（W1-b。`ADR-0060`）。** **TSS を書くのは「いま」で、
    // こちらは「次にこのタスクへ戻るとき、何を書くか」である。**
    // **切り替えがこの欄を読む。**
    #[cfg(not(feature = "ring3-test-drop-rsp0"))]
    crate::task::note_current_kernel_entry_stack_top(excursion_top);
    // **深さの欄も据える（W1-b）。** **スタック混在の検査が、どのスタックを
    // 期待してよいかをこれで決める。**
    //
    // **欄は「入っている遠征の数」である（W1-c-3b で直した）。** **W1-b は入口で
    // 増やす前の数（`depth`）を控えていた**——**最初の遠征の最中も欄が 0 で、検査が
    // カーネルスタックを期待する食い違いがあった**（`ADR-0060` の W1-c-3 の Addendum の表）。
    // **出口は戻した数を控えるので、こちらだけを直せば揃う。**
    crate::task::note_current_excursion_depth(depth + 1);
    #[cfg(feature = "ring3-test-drop-rsp0")]
    let _ = excursion_top;

    // Ring 3 に入ることを記す（例外による終了処理の条件3）。iretq の直前で立てる。
    // 破壊テスト (M5-e-4, no-fold-flag): 立てない。cli の #GP が終了処理されず dump+halt する。
    #[cfg(not(feature = "ring3-test-no-fold-flag"))]
    state.in_ring3.store(true, Ordering::SeqCst);

    // SAFETY: 偽フレームを積んで Ring 3 へ落ちる。ユーザーページは呼び出し側が
    // マップ済み。畳みで戻ってくる（callee-saved と RSP は longjmp が復元する）。
    unsafe {
        zeikos_enter_ring3(user_rip, user_stack_top);
    }

    // データセグメントを復元する。**iretq で Ring 3（低特権）へ落ちるとき、CPU は
    // DPL < CPL になった DS/ES/FS/GS を null 化し、#GP の特権変化で SS も null に
    // なる。** 例外による終了処理は iretq を経ない longjmp なので、これらは復元されない。
    // 64bit モードでは null セグメントでも実行は続くが、sti 前検査（ADR-0018 §2）が
    // DS/SS を実状態で照合するため、カーネルデータセレクタへ明示的に戻す。
    // SAFETY: KERNEL_DATA_SELECTOR は有効なカーネルデータセグメント。Ring 0 で
    // データセグメントを再ロードするだけ。
    unsafe {
        let sel = gdt::KERNEL_DATA_SELECTOR.bits() as u32;
        core::arch::asm!(
            "mov ds, {s:e}",
            "mov es, {s:e}",
            "mov ss, {s:e}",
            "mov fs, {s:e}",
            "mov gs, {s:e}",
            s = in(reg) sel,
            options(nostack, preserves_flags),
        );
    }

    // **ここへ戻った時点で IF=0 であることを確かめる（W1-c-3b）。**
    //
    // **戻る道は longjmp だけで**（`exit` は `syscall_entry`、終了処理は例外と Ctrl+C の入口から）、
    // **どれも IF=0 になった文脈から跳ぶ**（例外と Ctrl+C は割り込みゲートが IF を落とす。`exit` は、`int 0x80` なら
    // 割り込みゲートが、`syscall` 命令なら SFMASK が落とす。`super::system_call_entry`）。**longjmp は RFLAGS を
    // 戻さない。** **したがって下で欄を戻し終えるまで、切り替えは入らない**——**出口のウィンドウが
    // 閉じている根拠はこれだけなので、読みで済ませずに検算する。**
    if common::arch::x86_64::cpu::read_rflags() & RFLAGS_INTERRUPT_FLAG != 0 {
        report_resumed_with_interrupts_enabled();
    }

    // **深さと回復点を戻す（S11-2）。** 例外による終了処理で戻っても `exit` で戻ってもここを通る。
    state.depth.store(depth, Ordering::SeqCst);
    CURRENT_RECOVERY.store(previous_recovery, Ordering::SeqCst);

    // 例外による終了処理で戻った。RSP0 を呼び出し側が指定した上端へ戻す。
    // **入れ子のときは、親の遠征スタックの上端がそれである**（S11-2）——
    // 親はそのスタックの上で子を起動する処理をしている最中なので、
    // **メインの上端へ戻すと親のカーネルスタックが変わってしまう。**
    // SAFETY: main_rsp0_top は呼び出し元が使っているカーネルスタックの上端。
    unsafe {
        gdt::set_active_kernel_entry_stack_top(main_rsp0_top);
    }
    // **タスクの欄も戻す（W1-b）。** **入れ子のときは親の遠征スタックの上端が
    // それである**——**上の `main_rsp0_top` と同じ値を入れる。**
    crate::task::note_current_kernel_entry_stack_top(main_rsp0_top);
    // **深さの欄も戻す（W1-b）。** **入れ子なら親の遠征の数へ、そうでなければ 0 へ**
    // （**欄は「入っている遠征の数」である**。入口の注記）。
    crate::task::note_current_excursion_depth(state.depth.load(Ordering::SeqCst));

    // **ウィンドウを戻す（S9-b-3-2b）。** ここは例外による終了処理で戻った場合も `exit` で戻った場合も
    // 通る（どちらの longjmp も `zeikos_enter_ring3` の復帰点へ帰る）。
    crate::syscall::set_user_window(previous_window.0, previous_window.1);
}

/// 遠征スタックと回復点の添字が範囲外だった（W1-c-3c）。**止める。**
///
/// **別の関数にしてある理由**——**呼ぶ側のフレームを広げないため**（`panic!` の一時値。
/// `ADR-0060` の W1-c-3 の Addendum のフレームの表）。
#[inline(never)]
#[cold]
fn report_excursion_index_out_of_range(slot: usize, depth: usize) -> ! {
    panic!(
        "ring3: excursion slot {slot} / depth {depth} is out of range (USER_TASK_SLOTS = {USER_TASK_SLOTS}, \
         MAX_EXCURSION_DEPTH = {MAX_EXCURSION_DEPTH}); it used to be clamped to 0 silently (W1-c-3c)"
    );
}

/// 遠征の入口で、戻す RSP0 が 0 だった（W1-c-3c）。**止める。**
#[inline(never)]
#[cold]
fn report_zero_rsp0_at_excursion_entry() -> ! {
    panic!(
        "ring3: the RSP0 to restore after the excursion is 0; the next kernel entry from Ring 3 \
         would push onto address 0 (W1-c-3c)"
    );
}

/// RFLAGS の割り込み許可フラグ（IF。bit 9）。
const RFLAGS_INTERRUPT_FLAG: u64 = 1 << 9;

/// 遠征から IF=1 で戻ってきた（W1-c-3b）。**止める。**
///
/// **出口で欄を戻し終えるまでのウィンドウが閉じているのは、戻った時点で IF=0 だからである**
/// （[`run_excursion`] の注記）。**それが崩れたら、切り替えが欄と実物の食い違う瞬間に入りうる**
/// ——**静かに効く側なので止める。**
///
/// **別の関数にしてある理由**——**[`run_excursion`] のフレームを広げないため**（`panic!` の一時値。
/// `ADR-0060` の W1-c-3 の Addendum のフレームの表）。
#[inline(never)]
#[cold]
fn report_resumed_with_interrupts_enabled() -> ! {
    panic!(
        "ring3: returned from an excursion with interrupts enabled; the window before the task's \
         RSP0 and depth fields are restored is open to a switch (W1-c-3b)"
    );
}

/// `exception_entry` が呼ぶ。今この例外を終了処理してよいかを判定する。
///
/// 呼び出し側で「ベクタ==13」「CS.RPL==3」を確認済みで、ここでは今 Ring 3 に
/// いることを見る。**フォルト RIP は見ない**（`fault_rip` の doc）。
pub fn should_fold() -> bool {
    state().in_ring3.load(Ordering::SeqCst)
}

/// Ring 3 からカーネルへ入ったことを記す（S8-b）。**入ってすぐに呼ぶこと。**
///
/// 呼ぶ前の値を返す。**Ring 3 から入ったのなら真のはず**なので、呼び出し側は
/// 記録して後から突き合わせられる。
///
/// 現在の呼び出し元は `syscall_entry` だけである。例外の側は
/// [`record_and_fold`] が同じことを行う（あちらは戻らないので分けてある）。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - ユーザーからカーネルへ入ったことを記し、前の値を返す。呼ぶのはシステムコールの入口（`crate::syscall`）で、
///   入ってすぐに呼ぶ。
pub fn note_kernel_entry_from_user() -> bool {
    state().in_ring3.swap(false, Ordering::SeqCst)
}

/// Ring 3 へ返ることを記す（S8-b）。**iretq の直前で呼ぶこと。**
///
/// # 契約（境界の関数。2026-09-30）
///
/// - ユーザーへ返ることを記す。呼ぶのはシステムコールの入口の終わり（`crate::syscall`）で、戻る直前に呼ぶ。
pub fn note_return_to_user() {
    state().in_ring3.store(true, Ordering::SeqCst);
}

/// Ring 3 由来の例外を終了処理する。ベクタ・フォルト RIP・CS・RSP とハンドラ RSP を記録し、
/// **[`leave_user_mode`] で遠征の呼び出し元へ戻る。戻らない。**
///
/// **`ExcursionState::in_ring3` を降ろすのは [`leave_user_mode`] の側である**（S9-b-3-1 で切り出した）。
/// ここが持つのは「畳みに固有の記録」だけである。
///
/// # Safety
///
/// [`should_fold`] とベクタ/CS.RPL の判別が全て真のときだけ呼ぶこと。
/// `RECOVERY` が [`run_excursion`] で保存済みであること（遠征中なら必ずそう）。
pub unsafe fn record_and_fold(
    fault_vector: u64,
    fault_cs: u64,
    fault_rip: u64,
    fault_rsp: u64,
    fault_cr2: u64,
    fault_error_code: u64,
    handler_rsp: u64,
) -> ! {
    // **1 回だけ引く（W1-c-3。[`run_excursion`] の同じ箇所の注記）。**
    let record = FaultRecord {
        fault_vector,
        fault_cs,
        fault_rip,
        fault_rsp,
        fault_cr2,
        fault_error_code,
        handler_rsp,
    };
    record.store_into(state());
    // **池のスレッドのタスクの Ring 3 の例外は、畳まずにスレッドを終える**（M3a の 3-1b。2026-10-14。`ADR-0085` の
    // Addendum）。池のタスクは回復点を持たない。記録はプロセス（スロット）の遠征の状態にも書く——主スレッドが次の
    // システムコールの戻りで出た後、プロセスの終わり方を `Folded(ベクタ)` として読むのは、スロットの状態だからである
    // （`crate::userland` の `excursion_fault_number`）。終える本体は共通の側（`crate::task`）。
    if let ExcursionHome::Thread(index) = current_home() {
        record.store_into(&EXCURSION_STATE[current_excursion_slot()]);
        crate::task::finish_thread_task_on_fault(index, fault_vector, fault_rip, fault_cr2);
    }
    // SAFETY: 呼び出し側契約により遠征中で、RECOVERY は保存済み。
    unsafe { leave_user_mode() }
}

/// 例外による終了処理の記録の 1 組（[`record_and_fold`] が書く）。**書く先が 2 つになったので型にした**（スレッドの置き場と、
/// そのスレッドのプロセスのスロット）。
struct FaultRecord {
    fault_vector: u64,
    fault_cs: u64,
    fault_rip: u64,
    fault_rsp: u64,
    fault_cr2: u64,
    fault_error_code: u64,
    handler_rsp: u64,
}

impl FaultRecord {
    /// `state` へ書き、畳んだ印を立てる。
    fn store_into(&self, state: &ExcursionState) {
        state
            .fault_vector
            .store(self.fault_vector, Ordering::SeqCst);
        state.fault_rip.store(self.fault_rip, Ordering::SeqCst);
        state.fault_cs.store(self.fault_cs, Ordering::SeqCst);
        state.fault_cr2.store(self.fault_cr2, Ordering::SeqCst);
        state
            .fault_error_code
            .store(self.fault_error_code, Ordering::SeqCst);
        state.fault_rsp.store(self.fault_rsp, Ordering::SeqCst);
        state.handler_rsp.store(self.handler_rsp, Ordering::SeqCst);
        state.folded.store(true, Ordering::SeqCst);
    }
}

/// Ring 3 を出てカーネルへ戻る（S9-b-3-1）。**戻らない。**
///
/// `ExcursionState::in_ring3` を降ろし、longjmp で [`run_excursion`] の呼び出し元へ帰る。
///
/// # 理由を問わない
///
/// **この関数は「なぜ Ring 3 を出るのか」を知らない。** 記録は呼び出し側が
/// 済ませてから来る。**例外による終了処理**（[`record_and_fold`]。ベクタ・RIP・CS・CR2 を
/// 記録する）と、**プロセスの終了**（S9-b-3-1 で足す。戻り値を記録する）が
/// 利用者である。
///
/// # なぜ切り出したか
///
/// **切り出した時点で利用者が 2 つある。** 1 つのときに切り出せば先回りだが、
/// 2 つ目が来た時点で切るのは「同じ変更を 2 度加えることになった」側である
/// （`map_4kib` と `map_user_4kib` の統合の合図に書いた形）。
///
/// **切らずに `record_and_fold` を使い回すと、名前と doc が意味の外へ伸びる。**
/// あれは「例外を畳む」関数で、**プロセスの終了は例外ではない。**
///
/// # 契約（境界の関数。2026-09-30）
///
/// - ユーザーを出て、[`run_excursion`] の呼び出し元へ戻る（この関数からは戻らない）。出る理由の記録は、呼ぶ側が
///   先に済ませる（上の節）。
/// - 共通の側で呼ぶのは、プロセスの終了（`crate::syscall` の `exit`）だけである。longjmp で戻るので、BKL は
///   呼ぶ前に解いておく（`crate::bkl` の `UNWINDLESS_RELEASE_ENTRIES`）。
///
/// # Safety
///
/// `RECOVERY` が [`run_excursion`] で保存済みであること（遠征中なら必ずそう）。
/// Ring 3 から入ったカーネル文脈から呼ぶこと。
pub unsafe fn leave_user_mode() -> ! {
    // **池のスレッドのタスクには回復点が無い（M3a。2026-10-14）**——スレッドの `exit` は切り替えで出る
    // （`crate::task::park_finished_thread_task`）。スレッドの中の例外（[`record_and_fold`]）・プロセスを終わらせる
    // 呼び出し（`crate::syscall` の入口）・Ctrl+C（`crate::interrupts` は池のタスクでは畳まない）は、3-1b でそれぞれの
    // 道を持つので、ここへは来ない。**来たら想定の外で、名指しして止まる**（0 へ longjmp して黙って壊れる形にしない）。
    if let ExcursionHome::Thread(index) = current_home() {
        report_thread_task_without_a_recovery(index);
    }
    state().in_ring3.store(false, Ordering::SeqCst);
    // SAFETY: 呼び出し側契約により RECOVERY は保存済み。longjmp は RSP と
    // callee-saved を復元して復帰 RIP へ飛ぶ。戻らない。
    unsafe { zeikos_resume_from_ring3() }
}

/// 池のスレッドのタスクが、回復点への longjmp で Ring 3 を出ようとした（M3a。2026-10-14）。**止める。**
///
/// **名指しの行である**——`thread task` と `has no recovery point` が目印。3-1b で、スレッドの中の例外・プロセスを終わらせる
/// 呼び出し・Ctrl+C はそれぞれ別の道を持ったので、ここへ来るのは想定の外である。
#[inline(never)]
#[cold]
fn report_thread_task_without_a_recovery(index: usize) -> ! {
    panic!(
        "ring3: thread task {index} (pool index) has no recovery point to leave user mode through; every known way \
         out of a thread task is handled before this point, so this is unexpected; halting"
    );
}

/// 例外による終了処理が起きたか（遠征後の会計）。
pub fn folded() -> bool {
    state().folded.load(Ordering::SeqCst)
}

/// 中断で出ることを記す（S12 前の対策、C）。**`leave_user_mode` の直前に呼ぶ。**
pub fn note_interrupted() {
    state().interrupted.store(true, Ordering::SeqCst);
}

/// 中断で出たか（遠征後の会計）。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 直前の遠征が中断で出たかを読むだけで、何も変えない。
pub fn excursion_interrupted() -> bool {
    state().interrupted.load(Ordering::SeqCst)
}

/// 例外による終了処理の記録ひとそろい（S11-5）。**入れ子の遠征をまたいで持ち出すためだけの型である。**
///
/// # なぜ要るのか
///
/// [`run_excursion`] は入場時にこの一式を 0 へ戻し、**戻るときには復元しない。**
/// 遠征が 1 段だけの間はそれで正しかった——**次の遠征が始まるまで、
/// 誰も前の遠征の記録を必要としない。**
///
/// **`spawn` が入れ子を作ると、そうではなくなる。** 子の遠征が親の記録を
/// 0 で潰し、**親が終了させられたのか終了したのかを、親の判定行が示せなくなる。**
///
/// **`crate::vfs::swap_current_files` と `crate::syscall::set_user_window` と
/// 同じ形である**——遠征の前に控え、戻ったら戻す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldRecord {
    folded: bool,
    /// 中断で出たか（S12 前の対策、C）。**入れ子で持ち出すものに含める**——
    /// 含めないと、子を止めたことが親の判定行に出る。
    interrupted: bool,
    vector: u64,
    rip: u64,
    rsp: u64,
    handler_rsp: u64,
    cs: u64,
    cr2: u64,
    error_code: u64,
}

/// 今の例外による終了処理の記録を控える（S11-5）。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 今の遠征の終了処理の記録をコピーして返すだけで、何も変えない。
/// - 呼ぶのは `spawn`（`crate::userland`）で、子の遠征の前に親の記録を控える（戻すのは [`restore_fold_record`]）。
pub fn save_fold_record() -> FoldRecord {
    // **1 回だけ引く（W1-c-3。[`run_excursion`] の同じ箇所の注記）。**
    let state = state();
    FoldRecord {
        folded: state.folded.load(Ordering::SeqCst),
        interrupted: state.interrupted.load(Ordering::SeqCst),
        vector: state.fault_vector.load(Ordering::SeqCst),
        rip: state.fault_rip.load(Ordering::SeqCst),
        rsp: state.fault_rsp.load(Ordering::SeqCst),
        handler_rsp: state.handler_rsp.load(Ordering::SeqCst),
        cs: state.fault_cs.load(Ordering::SeqCst),
        cr2: state.fault_cr2.load(Ordering::SeqCst),
        error_code: state.fault_error_code.load(Ordering::SeqCst),
    }
}

/// 控えた例外による終了処理の記録を戻す（S11-5）。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 控えた記録を書き戻す。呼ぶのは `spawn`（`crate::userland`）で、子の遠征から戻った後に、親の記録を
///   元へ戻す。
pub fn restore_fold_record(record: FoldRecord) {
    // **1 回だけ引く（W1-c-3。[`run_excursion`] の同じ箇所の注記）。**
    let state = state();
    state.folded.store(record.folded, Ordering::SeqCst);
    state
        .interrupted
        .store(record.interrupted, Ordering::SeqCst);
    state.fault_vector.store(record.vector, Ordering::SeqCst);
    state.fault_rip.store(record.rip, Ordering::SeqCst);
    state.fault_rsp.store(record.rsp, Ordering::SeqCst);
    state
        .handler_rsp
        .store(record.handler_rsp, Ordering::SeqCst);
    state.fault_cs.store(record.cs, Ordering::SeqCst);
    state.fault_cr2.store(record.cr2, Ordering::SeqCst);
    state
        .fault_error_code
        .store(record.error_code, Ordering::SeqCst);
}

/// 記録したフォルト時 RSP（Ring 3 のユーザースタックのはず）。
pub fn fault_rsp() -> u64 {
    state().fault_rsp.load(Ordering::SeqCst)
}

/// 記録した #GP ハンドラの RSP（RSP0 = 遠征専用スタックのはず）。
pub fn handler_rsp() -> u64 {
    state().handler_rsp.load(Ordering::SeqCst)
}

/// 記録したフォルト時 CS（Ring 3 由来なら RPL=3）。
pub fn fault_cs() -> u64 {
    state().fault_cs.load(Ordering::SeqCst)
}

/// 終了処理した例外の番号（x86 ではベクタ）。呼び出し側が予期と突き合わせる。
///
/// # 契約（境界の関数。2026-09-30）
///
/// - 直前の遠征の終了処理が記録した例外の番号を読むだけで、何も変えない。呼ぶ側が予期と突き合わせる。
pub fn excursion_fault_number() -> u64 {
    state().fault_vector.load(Ordering::SeqCst)
}

/// 終了処理した例外のフォルト RIP。呼び出し側が予期と突き合わせる。
pub fn fault_rip() -> u64 {
    state().fault_rip.load(Ordering::SeqCst)
}

/// 終了処理した例外のフォルト CR2（`ExcursionState::fault_cr2`）。**ベクタが 14 のときだけ読むこと。**
pub fn fault_cr2() -> u64 {
    state().fault_cr2.load(Ordering::SeqCst)
}

/// 終了処理した例外のエラーコード（`ExcursionState::fault_error_code`）。
pub fn fault_error_code() -> u64 {
    state().fault_error_code.load(Ordering::SeqCst)
}

/// 実行できないページから命令を取り出そうとしたときの、#PF のエラーコード（2026-10-03）。
///
/// `P`（bit 0）| `U`（bit 2）| `I/D`（bit 4）= 0x15。**ページは在り（`P=1`）、ユーザーから届くが、命令の取り出しが
/// 許されていない。** 「不在」（`P=0`）とも、「書きの違反」（`W=1`）とも違う。
pub const INSTRUCTION_FETCH_REFUSED: u64 = 0b1_0101;

/// 直前の遠征が、単発の実行のフラグ（TF）によるデバッグ例外で、`stop` のアドレスで止められたか（2026-10-04。純粋な読み）。
///
/// **見るのは 4 つである**——例外で終了させられたこと、ベクタが 1（#DB）であること、止まったアドレスが `stop` であること
/// （トラップなので、実行し終えた命令の次のアドレスが報告される）、Ring 3 から来たこと。
///
/// **畳まれたこと自体が、デバッグ例外が IST5 の上で配送されたことの観測である**——畳む前に、処理が「そのベクタの
/// ゲートが指すスタック」の上で走っていることを確かめている（`idt` の `exception_frame_is_trustworthy`）。
///
/// # 契約（境界の関数）
///
/// - 遠征から戻った後に呼ぶ。読むだけで、何も変えない。
/// - 共通の側は、単発の実行で止められるプログラムの終わり方を、これで判定する（CPU に固有の値を、共通の側に
///   書かないため）。
pub fn stopped_after_one_step_at(stop: u64) -> bool {
    folded() && excursion_fault_number() == 1 && fault_rip() == stop && (fault_cs() & 0b11) == 3
}

/// 直前の遠征が、互換モード（32 ビットのコードセグメント）から打った `syscall` 命令で終わらせられたか（2026-10-04。
/// 純粋な読み）。`instruction` は、その `syscall` 命令のアドレスである。
///
/// **見るのは 4 つである**——例外で終了させられたこと、ベクタが 6（無効な命令）であること、32 ビットのユーザーの
/// コードセグメントから来たこと、止まったアドレスが命令の位置か、その次であること。**止まるアドレスは、CPU の製造元で違う**——
/// Intel の石は命令そのものを無効として `#UD` を起こす（命令の位置）。AMD の石は `CSTAR` の飛び先へ来て、スタブが
/// 終わらせる（戻り先＝命令の次の位置を記録する）。
///
/// # 契約（境界の関数）
///
/// - 遠征から戻った後に呼ぶ。読むだけで、何も変えない。
pub fn stopped_at_compat_system_call(instruction: u64) -> bool {
    folded()
        && excursion_fault_number() == 6
        && fault_cs() == u64::from(crate::arch::x86_64::gdt::USER_CODE32_SELECTOR.bits())
        && (fault_rip() == instruction || fault_rip() == instruction + 2)
}

/// 直前の遠征が、`target` のアドレスから命令を取り出そうとして止められたか（2026-10-03。純粋な読み）。
///
/// **見るのは 5 つである**——例外で終了させられたこと、ベクタが 14（#PF）であること、止まったアドレスと CR2 の両方が
/// `target` であること（命令の取り出しの違反は、取り出そうとしたアドレスで起きる）、エラーコードが
/// [`INSTRUCTION_FETCH_REFUSED`] であること、Ring 3 から来たこと。
///
/// # 契約（境界の関数）
///
/// - 遠征から戻った後に呼ぶ。読むだけで、何も変えない。
/// - 共通の側は、実行できないページへ跳ぶプログラムの終わり方を、これで判定する（CPU に固有の値を、共通の側に
///   書かないため）。
pub fn stopped_fetching_instruction_at(target: u64) -> bool {
    folded()
        && excursion_fault_number() == 14
        && fault_rip() == target
        && fault_cr2() == target
        && fault_error_code() == INSTRUCTION_FETCH_REFUSED
        && (fault_cs() & 0b11) == 3
}
