//! 最小の VFS（S10-b）。
//!
//! **`inode` と `file` の概念だけを置く。** trait は引かず、`dentry` も置かない
//! （`docs/roadmap.md` の S10 で決めた）。**名前と概念は Linux に寄せ、
//! 間接は入れない。**
//!
//! # trait を引かない理由
//!
//! **実装が 1 つしかない段階の境界は、形を誤りやすい。** 抽出の条件は
//! **「2 つ目のファイルシステムを足すとき、または同じ操作を 2 箇所で書いたとき」**
//! である。**どちらもまだ起きていない。**
//!
//! # `dentry` を置かない理由
//!
//! あれは**キャッシュと参照カウントが目的の構造**である。**引く回数が問題に
//! なっていないので、パス解決は毎回ルートから辿れば足りる**
//! （`common::ext2::Ext2::lookup`）。
//!
//! # Linux との対応
//!
//! | ここ | Linux |
//! |---|---|
//! | [`Inode`] | `struct inode`（+ `ext2_inode_info`） |
//! | [`File`] | `struct file` |
//! | [`FileTable`] | `files_struct` |
//!
//! **Linux は VFS の `inode` と ext2 のオンディスク inode を別の型に分け、
//! `ext2_inode_info` で繋いでいる。** ここでは繋ぎを置かず、
//! **[`Inode`] が [`common::ext2::Inode`] を直に持つ。**
//! **2 つ目のファイルシステムを足すときに、そこが分かれる場所である。**

use common::critical::Locked;
use common::ext2;

/// 根のファイルシステムを組み立てる。
///
/// # 毎回組み立て直す
///
/// **`Ext2` は状態を持たない**——イメージを借り、superblock から読んだ値をコピーしているだけ
/// である。**組み立ては superblock を 1 回読むだけなので、静的に持ち回るより安い。**
/// **借用を `static` へ置かずに済む**ぶん、形も単純になる。
pub fn root_filesystem() -> Result<ext2::Ext2<'static>, ext2::Ext2Error> {
    ext2::Ext2::parse(root_image())
}

/// 根のイメージの在り処（S12-b の 1 段目）。**0 なら、まだ複製へ向いていない。**
///
/// # なぜ差し替えるのか
///
/// **書く先と読む先を同じにするためである。** S12-a はイメージをフレームへ複製したが、
/// **読む側は `.rodata` の埋め込みを見たままだった。**
/// **そのまま書き始めると、書いた先と読む先が別物になる。**
///
/// # 向ける前は空である（P-e）
///
/// **複製は起動の途中で作られる。** **それより前は読む先が無い**——
/// **埋め込みを外したので、返せるものが空しか無い**（`ADR-0034` の Addendum）。
static ROOT_IMAGE_PTR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// [`ROOT_IMAGE_PTR`] が指す長さ。
static ROOT_IMAGE_LEN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// 根のイメージを複製へ向ける（S12-b の 1 段目）。**複製した側が 1 度だけ呼ぶ。**
pub fn set_root_image(image: &'static [u8]) {
    ROOT_IMAGE_LEN.store(image.len(), core::sync::atomic::Ordering::SeqCst);
    ROOT_IMAGE_PTR.store(
        image.as_ptr() as usize,
        core::sync::atomic::Ordering::SeqCst,
    );
}

/// いま読んでいるイメージ。
///
/// # 埋め込みイメージは外した（P-e。`ADR-0034` の Addendum）
///
/// **イメージの出どころは装置だけである。** **複製へ向く前は空を返す**——
/// **以前は埋め込みの側を返していたが、その埋め込みが無い。**
/// **空なら [`root_filesystem`] が `TooShort` で返るので、黙って別のものを
/// 読むことにはならない**（ホストのテストビルドと同じ形である）。
///
/// **破壊テスト `fs-read-from-rodata-test` は消した。** **戻す先が無い**——
/// **読む先が 1 つしかないので、あの破壊テストが守っていた性質は構造的に真である**
/// （`ADR-0034` の Addendum の引き継ぎの表）。
pub fn root_image() -> &'static [u8] {
    let ptr = ROOT_IMAGE_PTR.load(core::sync::atomic::Ordering::SeqCst);
    let len = ROOT_IMAGE_LEN.load(core::sync::atomic::Ordering::SeqCst);
    if ptr == 0 {
        return &[];
    }
    // SAFETY: [`set_root_image`] が渡した `&'static [u8]` の中身をそのまま
    // 組み直している。**複製先のフレームは起動中ずっと生きており、返さない。**
    unsafe { core::slice::from_raw_parts(ptr as *const u8, len) }
}

/// RAM 複製を可変で貸す（zi-c。ADR-0037 の「書き手の口」）。
///
/// **複製前（`ROOT_IMAGE_PTR` が 0）は `None` である。** **そのとき読めるイメージは
/// 無い**（P-e で埋め込みを外した。`ADR-0034` の Addendum）——
/// **貸す対象そのものが存在しない。**
///
/// # &mut と & の重なりが無いことの、参照生成箇所の全数列挙
///
/// このイメージへの参照が生成される場所は、次で全部である（zi-c で数えた。
/// **イメージへの参照を作る経路を足すときは、この列挙へ足すこと**）。
///
/// 1. [`root_filesystem`]（唯一の共有借用の構成点。`Ext2::parse(root_image())`）。
///    呼び出し元は 5 つで、**いずれも自分の呼び出しの中で借りて落とす**——
///    `sys_open` / `sys_read` / `sys_getdents64` / `sys_stat`
///    （`kernel/src/syscall.rs`）、`load_user_program`
///    （`kernel/src/userland.rs`。ELF を `SPAWN_IMAGES` へコピーしてから落とす——
///    **借りたまま Ring 3 へ入らないことは、あちらの「イメージをブロックごとにコピーする。
///    借りたままにできない」の doc が根拠である**）
/// 2. [`root_image`] の直接の呼び出し元は `kernel/src/main.rs` の判定行 1 箇所で、
///    **アドレスの値だけを読む**（参照を保持しない）
/// 3. 起動シーケンス（`copy_fs_image_to_frames` と exercise 群）。**スケジューラ
///    より前・Ring 3 より前の単一文脈**で、syscall はまだ来ない
///
/// そのうえで、重ならない根拠は 2 つである。
///
/// - **BKL が syscall どうしを直列化する**（§6）。上の 1 の借用は各 syscall の
///   呼び出し区間で閉じており、この関数が `&mut` を貸すのは別の syscall
///   （`sys_open` の truncate と `sys_write` の append）の区間である
/// - **貸す区間は closure の間だけである。** closure の中から
///   [`root_filesystem`] / [`root_image`] を呼び戻さないこと（いまの利用者は
///   `common::ext2` の純関数へ渡すだけである）
pub fn with_root_image_mut<R>(f: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
    let ptr = ROOT_IMAGE_PTR.load(core::sync::atomic::Ordering::SeqCst);
    let len = ROOT_IMAGE_LEN.load(core::sync::atomic::Ordering::SeqCst);
    if ptr == 0 {
        return None;
    }
    // SAFETY: `set_root_image` が渡した複製のフレームで、起動中ずっと生きている。
    // 生きた共有借用と重ならないことは、上の doc の全数列挙が示す。
    let image = unsafe { core::slice::from_raw_parts_mut(ptr as *mut u8, len) };
    Some(f(image))
}

/// 今 Ring 3 が使っている表（Linux の `current->files`）。
///
/// # 据えるのは遠征の前後である
///
/// **`syscall::set_user_window` と同じ形である**（S9-b-3-2b）。表はプロセスの
/// 持ち物だが、**`dispatch` はプロセスを知らない。** そこで遠征の間だけここへ
/// 据え、戻るときに引き取る。**入れ子にはならない**（Ring 3 の遠征は入れ子に
/// ならない）が、**前の値を返す形にしてあるので、入れ子になっても壊れない。**
///
/// # 既定値は空の表である
///
/// **据え忘れたときに、前のプロセスの fd が見える形にしない。**
/// 空の表なら、どの番号を引いても `BadDescriptor` である。
///
/// # スロットごとに持つ（W1-c-3）
///
/// **1 つだけだと、同時に走る 2 本が同じ表を据え合う。** **今のタスクのスロットで引く**
/// （`crate::arch::x86_64::current_excursion_slot`）。**既定の起動では必ずスロット 0 である**（W1-c-4 の
/// `concurrent-test` では、足した 1 本がスロット 1 の表を使う）。
static CURRENT_FILES: [Locked<FileTable>; crate::arch::x86_64::USER_TASK_SLOTS] =
    [const { Locked::new(FileTable::new()) }; crate::arch::x86_64::USER_TASK_SLOTS];

/// 表を据え、**据える前の表を `table` へ入れる**（入れ替える）。
///
/// **戻すのは呼び出し側の責任である**（`CURRENT_FILES` の doc）。もう 1 度呼べば元に戻る。
///
/// **表を値で受け渡さない**（2026-10-23）。デバッグのビルドでは、値で渡すたびに表のコピーが呼び出し側のカーネルのスタックに
/// 載る。値で受けて値で返す形では、`spawn` の道に表のコピーが 4 つ載っていた。
pub fn swap_current_files(table: &mut FileTable) {
    CURRENT_FILES[crate::arch::x86_64::current_excursion_slot()]
        .lock()
        .swap_with(table);
}

/// 今の表へ触る。**`dispatch` が `open` と `close` で使う。**
pub fn with_current_files<R>(body: impl FnOnce(&mut FileTable) -> R) -> R {
    body(&mut CURRENT_FILES[crate::arch::x86_64::current_excursion_slot()].lock())
}

/// 1 つのプロセスが同時に開けるファイルの数（S10-b。2026-10-23 に 16 から 32 へ上げた。`ADR-0091`）。**fd の上限はここ 1 か所で
/// 決める**——`prlimit64(RLIMIT_NOFILE)` の答えも、`FD_CLOEXEC` の印の幅の確かめも、[`MAX_END_HOLDERS`] も、この値から求める。
///
/// # なぜ 32 か（2026-10-23）
///
/// **Seinas のコンポジタは、クライアントが無くても 15 本、タスクバーが 1 つ繋がると 17 本の fd を持ち、16 を越えた**（Seinas の
/// 側の数え方）。クライアント 1 つにつき、接続のソケットと、`SCM_RIGHTS` で受ける共有メモリの fd が増える。32 なら、
/// 17 本の形からあと 15 本の余裕がある（クライアント 1 つにつき 2 本なら 7 つ）。
///
/// **表はプロセスの構造に値で入り、カーネルのスタックに載る。** `spawn` の道に残るのは構造の中の本体 1 つで、上限を 1 つ
/// 上げるごとにスタックが 96 バイト増える（2026-10-23 に、値で渡すコピーを除いた後。それまでは約 10 個載り、1 つごとに約
/// 960 バイト増えた。`ADR-0060` の 2026-10-23 の Addendum）。32 で、どのスタックもしきい値まで 6 KiB 以上残る（`ADR-0091`）。
/// **これより上げるときは、先に表をスロットと深さごとの `static` に置く形を考える。**
///
/// 表の大きさは下のテスト（`the_table_is_small_enough_to_live_inside_a_process`）の「4 KiB を越えない」でも縛られる——1 つの欄が
/// 96 バイトなので、越えないのは 42 までである。32 なら表は 3,088 バイトで、`FD_CLOEXEC` の印は `u32` にちょうど収まる。
///
/// # 以前の 16 の理由（S10-b）
///
/// **見込みの最大は 3 である。** この先で開く場面は
/// **`cat /etc/motd`（ファイル 1 本）**と**`ls`（ディレクトリ 1 本）**、
/// そして **S11 のシェルがリダイレクトを持つ場合の 3 本**である
/// （`docs/roadmap.md` の S11 の到達条件が `ls` と `cat` と `/bin/hello`）。
/// **16 は見込みの最大の 5 倍を超える余裕である。**
///
/// # なぜ固定配列か
///
/// **このカーネルの様式に合う**（`MAX_CPUS`・`WORKER_COUNT`・`TASK_COUNT`・
/// `MAX_PATH_COMPONENTS`、いずれも固定）。そして
/// **S6-c の 59 標本で裏づけた「定常経路に解放されない確保は無い」が守れる**
/// ——ヒープに載せると、開閉を繰り返す経路が新しい漂流の面になる。
///
/// **`ADR-0012` にもヒープにも触れずに閉じている。** S10-a はヒープを 1 バイトも
/// 使っておらず、この段階でも使わない。
///
/// # 足りなくなったら
///
/// **`ADR-0012` の解禁条件がそこにある**（`deferred-decisions.md` の
/// 「カーネルヒープの拡張」。条件は「S10-b で固定配列では足りないと分かったとき」）。
/// **Linux も `files_struct` に `fd_array[64]` を埋め込み、超えたときだけ
/// 別に確保する形である**——「まず固定配列」は Linux の形でもある。
pub const MAX_OPEN_FILES: usize = 32;

/// パイプの端・ソケットの端・listener の 1 つを、同時に指せるものの数の上限（2026-10-22）。**数は `u16` で持つ**
/// （`crate::pipe`・`crate::socket`。2026-11-30 に `u8` から広げた）ので、この値が 65,535 を越えないことを下の `assert!` が
/// コンパイルの時に確かめる。
///
/// fd の表は、スロットごとに遠征の深さの数までしか同時に在らない（`crate::process_state` の表と同じ形）。1 つの表は
/// [`MAX_OPEN_FILES`] まで持つ。ほかに、次の `spawn` へ渡すために側道へ置いた端（スロットごとに読み端と書き端の 2 つ）と、
/// 起動時の確かめがカーネルの側で持つ端（1 つ）がある。**`SCM_RIGHTS` で渡す途中のパイプの端も、端を指すものとして数える**
/// （2026-11-04。接続ごとに、向きごとに 1 つまで。[`CarriedFd`]）。**`u8` のときは、スロットを 4 にすると 281 になって越えた**
/// （4 × 2 × 32 + 8 + 1 + 16）ので、スロットを増やす前に広げた（2026-11-30）。
pub const MAX_END_HOLDERS: usize = crate::arch::x86_64::USER_TASK_SLOTS
    * crate::arch::x86_64::MAX_EXCURSION_DEPTH
    * MAX_OPEN_FILES
    + 2 * crate::arch::x86_64::USER_TASK_SLOTS
    + 1
    + 2 * crate::socket::MAX_CONNECTIONS;

const _: () = assert!(
    MAX_END_HOLDERS <= u16::MAX as usize,
    "the u16 counts of pipe ends, socket ends and listeners could overflow; widen them"
);

/// 標準入力の fd（Linux と同じ 0）。
pub const STDIN_FD: usize = 0;
/// 標準出力の fd（Linux と同じ 1）。
pub const STDOUT_FD: usize = 1;
/// 標準エラー出力の fd（Linux と同じ 2）。
pub const STDERR_FD: usize = 2;

/// 開いている実体（ファイルまたはディレクトリ）。
///
/// **中身は [`common::ext2::Inode`] を直に持つ。** Linux が `ext2_inode_info` で
/// 繋いでいる場所を、**実装が 1 つしかない今は繋がずにまとめている。**
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inode {
    ext2: ext2::Inode,
}

impl Inode {
    /// ext2 の inode から作る。
    pub fn from_ext2(inode: ext2::Inode) -> Self {
        Self { ext2: inode }
    }

    /// inode 番号。
    pub fn number(&self) -> u32 {
        self.ext2.number
    }

    /// `i_mode`（種別 + 許可）。
    pub fn mode(&self) -> u16 {
        self.ext2.mode
    }

    /// バイト長。
    pub fn size(&self) -> u64 {
        self.ext2.size
    }

    /// ハードリンク数。
    pub fn links_count(&self) -> u16 {
        self.ext2.links_count
    }

    /// 占めている 512 バイト単位のブロック数（Linux の `st_blocks` と同じ単位）。
    pub fn blocks_512(&self) -> u32 {
        self.ext2.blocks_512
    }

    /// ディレクトリか。
    pub fn is_directory(&self) -> bool {
        self.ext2.is_directory()
    }

    /// 通常ファイルか。
    pub fn is_regular_file(&self) -> bool {
        self.ext2.is_regular_file()
    }

    /// 中身の ext2 の inode。**ブロックを辿る側が要る**
    /// （`common::ext2::Ext2::file_block` が受け取る）。
    pub fn ext2(&self) -> &ext2::Inode {
        &self.ext2
    }
}

/// 開いたファイル 1 つ分（Linux の `struct file`）。
///
/// # 位置を持つのは `file` であって `inode` ではない
///
/// **同じ実体を 2 回開けば、位置は 2 つある。** Linux が位置を `struct file` に
/// 置いているのと同じ理由で、**[`Inode`] は位置を持たない。**
/// ソケットの fd の状態（`ADR-0064`）。**表の添字は `crate::socket` のものである。**
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketState {
    /// `socket()` の直後。**名前も接続もまだ無い。**
    Unbound,
    /// `bind` 済み（`listen` 前後とも）。**名前は listener が持つ。**
    Listener { listener: u8 },
    /// 繋がっている。**`accept` した側は `Server`、`connect` した側は `Client`。**
    Stream { conn: u8, side: crate::socket::Side },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum File {
    /// ファイルシステムの実体を開いたもの。
    ///
    /// `writable` は開いた向き（zi-c。ADR-0037）。**読みで開いたら偽、
    /// `O_WRONLY|O_TRUNC` で開いたら真である。** 向きの取り違えは
    /// 両方向とも `-EBADF`（syscall の側がコピーする）。
    Regular {
        inode: Inode,
        offset: u64,
        writable: bool,
        /// `flock` で持っているロックの番号（`crate::flock` の表の添字 + 1。0 なら持っていない。`ADR-0087`）。
        /// `close` で放す。**`F_DUPFD` のコピーには渡さない**（コピーは別の持ち主）。
        lock: u8,
    },
    /// 端末（S11-10）。**0 / 1 / 2 に据えてある。**
    ///
    /// # なぜ表の中に置くのか
    ///
    /// **番号で特別扱いすると、`open` が返した番号と衝突する。**
    /// 表に置けば、**`read` と `write` は番号ではなく中身で分岐する。**
    /// **ファイルへ書けるようになった段（S12）でも、同じ形のまま通る。**
    ///
    /// # 位置を持たない
    ///
    /// **端末は端まで戻れない。** 読んだバイトは消える。
    ///
    /// # エラーの出口かどうかを持つ（ADR-0046）
    ///
    /// **`errors`が真なのは`STDERR_FD`だけである。**
    /// **全画面のアプリが動く間、この出口へ来たものはカーネルが溜める**
    /// （`crate::syscall`の`sys_write`）。
    ///
    /// **番号（2）で見ない。** **表の中身で分岐するのはS11-10からの形で、
    /// `dup`が来ても性質が複製に付いて回る**（番号で見ると付いて回らない）。
    Terminal { errors: bool },
    /// パイプの読み端（`ADR-0063` の (b3)）。**`pipe` は `crate::pipe` の表の添字である。**
    ///
    /// **番号で見ない。** **`a | b` の右の fd 0 に据える**——**表の中身で分岐するので、
    /// `read` は端末と同じ経路の手前で分かれる。**
    ///
    /// `nonblocking` は待たない印（`O_NONBLOCK`。2026-11-04）である。立てるのは `pipe2(O_NONBLOCK)`・`fcntl(F_SETFL, O_NONBLOCK)`・
    /// `ioctl(FIONBIO)` で、ソケットと同じく fd の側が持つ（`SCM_RIGHTS` で運ぶと、印も一緒に運ぶ）。
    PipeRead { pipe: u8, nonblocking: bool },
    /// パイプの書き端（`ADR-0063` の (b3)）。**`a | b` の左の fd 1 に据える。** `nonblocking` は読み端と同じ。
    PipeWrite { pipe: u8, nonblocking: bool },
    /// unix ドメインのストリームソケット（`ADR-0064`）。**1 つの fd で読み書き両方**——
    /// **向きは [`SocketState::Stream`] の `side` が持つ。** **`socket` → `bind`/`listen` →
    /// `accept`、または `socket` → `connect` で、状態がその場で進む**（[`FileTable::set_socket_state`]）。
    ///
    /// `nonblocking` は待たない印（`O_NONBLOCK`）である。**立っていれば、`accept` と読み書きは待たずに `-EAGAIN` を返す。**
    /// 立てるのは `socket(SOCK_NONBLOCK)`・`accept4(SOCK_NONBLOCK)`・`fcntl(F_SETFL, O_NONBLOCK)`・`ioctl(FIONBIO)` で、
    /// **`accept` で受けた fd は listener の印を引き継がない**（Linux と同じ）。
    ///
    /// **`F_DUPFD` のコピーは、端を数える**（2026-10-22。以前は数えず、どちらか 1 つを閉じると [`File::release_end`] が端そのものを
    /// 閉じ、残ったほうも相手から見て閉じた形になった。2026-10-19 に、確かめのイメージのスレッドへ `try_clone` で渡して踏んだ）。
    /// パイプの端・listener・共有メモリも同じく数える。**印と状態はコピーごとに別に持つ**ので、コピーの後にどちらかで変えると、
    /// もう一方には効かない（Linux は open file description を共有する）。`bind` 前のソケットを複製してから片方で `bind`・
    /// `connect` すると、もう片方は `bind` 前のままである。
    Socket {
        state: SocketState,
        nonblocking: bool,
    },
    /// 共有メモリ（`ADR-0065`）。**`shm` は `crate::shm` の表の添字。** **`memfd_create` が作り、
    /// `mmap` が自分の空間へマップし、`sendmsg` の `SCM_RIGHTS` で相手の表へコピーされる。**
    ///
    /// **`offset` は `read`・`write`・`lseek` の位置**（2026-11-30）。Linux と違い、fd ごとに持つ——`F_DUPFD` のコピーは
    /// その時の位置をコピーし、その後は別々に進む。`SCM_RIGHTS` で受けた側は 0 から始まる（Linux は、どちらも同じ「開いた
    /// ファイル」の位置を分け合う）。終わりより先も指せる（`lseek` で置ける。Linux と同じ）。
    Shm { shm: u8, offset: u64 },
    /// 入力の生イベント（`ADR-0066` の Y-a）。**`read` が `struct input_event` を返す。**
    ///
    /// **前景の持ち主だけが `open_input` で開ける**（開く時点の1箇所で守る。`ADR-0066` の
    /// 「入力 fd の前景の関所」）。**`SCM_RIGHTS` は shm とパイプの端の fd だけを運ぶので、この fd は相手の表へコピーされない**
    /// （開いた持ち主に留まる）。
    ///
    /// **`open` は開いたごとの番号で、参照を数える**（2026-10-19。`crate::input::open_handle`）。キーボードは 1 つだが、
    /// epoll の項目は開いたごとに分けて持つ——ほかの者が入力の fd を開いて閉じても、自分の項目は外れない（`ADR-0088`）。
    Input { open: u8 },
    /// 画面（`ADR-0066` の Y-c）。**持っている間は図形モードである。**
    ///
    /// **前景の系統だけが `open_screen` で開ける**（`crate::input::caller_is_foreground`）。
    /// **開くと図形モードへ入り、解放（`close` かプロセスの終わり）で抜ける**
    /// （[`File::release_end`]）。**`mmap` がバックバッファをマップし、`ioctl` が形を答えてコピーする。**
    /// **画面は 1 つなので添字を持たない。** **`SCM_RIGHTS` は shm とパイプの端の fd だけを運ぶので、
    /// この fd も相手の表へコピーされない。**
    Screen,
    /// eventfd（2026-10-19）。**`id` は `crate::eventfd` の表の番号で、参照を数える**——`F_DUPFD` のコピーは同じ項目を
    /// 指し、最後のコピーを閉じたときに空ける（[`File::release_end`]）。`nonblocking` は待たない印（`EFD_NONBLOCK`・
    /// `F_SETFL`・`FIONBIO`）で、ソケットと同じく fd の側が持つ。
    EventFd { id: u8, nonblocking: bool },
    /// timerfd（2026-10-19）。**`id` は `crate::timerfd` の表の番号で、参照を数える**（eventfd と同じ）。`nonblocking` は
    /// 待たない印（`TFD_NONBLOCK`・`F_SETFL`・`FIONBIO`）。
    TimerFd { id: u8, nonblocking: bool },
    /// epoll（2026-10-19。`ADR-0088`）。**`id` は `crate::epoll` の表の番号で、参照を数える**（`F_DUPFD` のコピーは同じ
    /// epoll を指す。wayland-backend の epoll を複製して calloop の epoll へ入れる形）。
    Epoll { id: u8 },
}

impl File {
    /// パイプの読み端なら、その添字。
    pub fn pipe_read_end(&self) -> Option<u8> {
        self.pipe_read_parts().map(|(pipe, _)| pipe)
    }

    /// パイプの書き端なら、その添字。
    pub fn pipe_write_end(&self) -> Option<u8> {
        self.pipe_write_parts().map(|(pipe, _)| pipe)
    }

    /// パイプの読み端なら、その添字と待たない印（2026-11-04）。
    pub fn pipe_read_parts(&self) -> Option<(u8, bool)> {
        match self {
            Self::PipeRead { pipe, nonblocking } => Some((*pipe, *nonblocking)),
            _ => None,
        }
    }

    /// パイプの書き端なら、その添字と待たない印（2026-11-04）。
    pub fn pipe_write_parts(&self) -> Option<(u8, bool)> {
        match self {
            Self::PipeWrite { pipe, nonblocking } => Some((*pipe, *nonblocking)),
            _ => None,
        }
    }

    /// ソケットなら、その状態。
    pub fn socket_state(&self) -> Option<SocketState> {
        match self {
            Self::Socket { state, .. } => Some(*state),
            _ => None,
        }
    }

    /// ソケットなら、待たない印が立っているか。
    pub fn socket_nonblocking(&self) -> Option<bool> {
        match self {
            Self::Socket { nonblocking, .. } => Some(*nonblocking),
            _ => None,
        }
    }

    /// 待たない印を持つ種類（ソケット・eventfd・timerfd・パイプの端）なら、その印（`F_GETFL` が読む。2026-10-19。パイプの端は
    /// 2026-11-04）。
    pub fn nonblocking(&self) -> Option<bool> {
        match self {
            Self::Socket { nonblocking, .. }
            | Self::EventFd { nonblocking, .. }
            | Self::TimerFd { nonblocking, .. }
            | Self::PipeRead { nonblocking, .. }
            | Self::PipeWrite { nonblocking, .. } => Some(*nonblocking),
            _ => None,
        }
    }

    /// eventfd なら、その番号と待たない印（2026-10-19）。
    pub fn eventfd_parts(&self) -> Option<(u8, bool)> {
        match self {
            Self::EventFd { id, nonblocking } => Some((*id, *nonblocking)),
            _ => None,
        }
    }

    /// timerfd なら、その番号と待たない印（2026-10-19）。
    pub fn timerfd_parts(&self) -> Option<(u8, bool)> {
        match self {
            Self::TimerFd { id, nonblocking } => Some((*id, *nonblocking)),
            _ => None,
        }
    }

    /// epoll なら、その番号（2026-10-19）。
    pub fn epoll_id(&self) -> Option<u8> {
        match self {
            Self::Epoll { id } => Some(*id),
            _ => None,
        }
    }

    /// epoll の項目として見張れるなら、そのオブジェクト（`epoll_ctl`。2026-10-19）。**普通のファイル・端末・共有メモリー・
    /// 画面・繋がっていないソケットは `None`**（`-EPERM`。Linux も普通のファイルを断る）。
    pub fn epoll_source(&self) -> Option<crate::epoll::Source> {
        use crate::epoll::Source;
        match self {
            Self::Socket {
                state: SocketState::Listener { listener },
                ..
            } => Some(Source::Listener {
                listener: *listener,
            }),
            Self::Socket {
                state: SocketState::Stream { conn, side },
                ..
            } => Some(Source::Stream {
                conn: *conn,
                side: *side as u8,
            }),
            Self::PipeRead { pipe, .. } => Some(Source::PipeRead { pipe: *pipe }),
            Self::PipeWrite { pipe, .. } => Some(Source::PipeWrite { pipe: *pipe }),
            Self::EventFd { id, .. } => Some(Source::EventFd { id: *id }),
            Self::TimerFd { id, .. } => Some(Source::TimerFd { id: *id }),
            Self::Epoll { id } => Some(Source::Epoll { id: *id }),
            Self::Input { open } => Some(Source::Input { open: *open }),
            Self::Regular { .. }
            | Self::Terminal { .. }
            | Self::Shm { .. }
            | Self::Screen
            | Self::Socket {
                state: SocketState::Unbound,
                ..
            } => None,
        }
    }

    /// コピーを作る（`F_DUPFD`）。**参照を数える種類は、数を 1 つ足す**（2026-10-19。eventfd・timerfd・epoll・入力。2026-10-22 に
    /// パイプの両端・ソケットの接続と listener・共有メモリを足した）。`flock` のロックはコピーに渡さない（`ADR-0087`。コピーは
    /// 別の持ち主）。**足した数は [`File::release_end`] が 1 つずつ引き、最後の 1 つで端を閉じる・フレームを返す。**
    pub fn duplicate(&self) -> Self {
        let mut copy = *self;
        match &mut copy {
            Self::Regular { lock, .. } => *lock = 0,
            Self::PipeRead { pipe, .. } => {
                crate::pipe::attach_read_end(*pipe);
            }
            Self::PipeWrite { pipe, .. } => {
                crate::pipe::attach_write_end(*pipe);
            }
            Self::Socket {
                state: SocketState::Stream { conn, side },
                ..
            } => crate::socket::attach_end(*conn, *side),
            Self::Socket {
                state: SocketState::Listener { listener },
                ..
            } => crate::socket::attach_listener(*listener),
            Self::Shm { shm, .. } => {
                crate::shm::attach(*shm);
            }
            Self::EventFd { id, .. } => crate::eventfd::attach(*id),
            Self::TimerFd { id, .. } => crate::timerfd::attach(*id),
            Self::Epoll { id } => crate::epoll::attach(*id),
            Self::Input { open } => crate::input::attach_handle(*open),
            _ => {}
        }
        copy
    }

    /// [`File::duplicate`] で足した数を戻す（置けなかったコピー。2026-10-22）。**数を足した種類だけ**を [`File::release_end`] で
    /// 1 つ引く——元の fd が持ったままなので、最後の 1 つにはならず、端は閉じない・起こさない・フレームは返らない。
    /// 数を持たない種類（画面など）は何もしない（`release_end` を呼ぶと、画面なら図形モードから抜けてしまう）。
    pub fn undo_duplicate(&self) {
        match self {
            Self::PipeRead { .. }
            | Self::PipeWrite { .. }
            | Self::Socket {
                state: SocketState::Stream { .. } | SocketState::Listener { .. },
                ..
            }
            | Self::Shm { .. }
            | Self::EventFd { .. }
            | Self::TimerFd { .. }
            | Self::Epoll { .. }
            | Self::Input { .. } => self.release_end(),
            Self::Regular { .. }
            | Self::Terminal { .. }
            | Self::Screen
            | Self::Socket {
                state: SocketState::Unbound,
                ..
            } => {}
        }
    }

    /// 種類の名前（判定行と、受けて無視した求めの行に出す）。
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Regular { .. } => "regular file",
            Self::Terminal { .. } => "terminal",
            Self::PipeRead { .. } => "pipe read end",
            Self::PipeWrite { .. } => "pipe write end",
            Self::Socket { .. } => "socket",
            Self::Shm { .. } => "shared memory",
            Self::Input { .. } => "input",
            Self::Screen => "screen",
            Self::EventFd { .. } => "eventfd",
            Self::TimerFd { .. } => "timerfd",
            Self::Epoll { .. } => "epoll",
        }
    }

    /// パイプとソケットの端を返す（`ADR-0063` の (b3)、`ADR-0064`）。**閉じる経路はここへ
    /// 集める**——**`close` からも、表の `Drop`（プロセスの終わり）からも来る。**
    pub fn release_end(&self) {
        match self {
            // **手放す端を指す epoll の項目は、最後の 1 つを閉じたときだけ外す**（2026-10-19。`crate::epoll` の「項目が指すもの」。
            // 2026-10-22 に端を数える形にしてから、コピーの 1 つを閉じても外れない）。
            Self::PipeRead { pipe, .. } => {
                if crate::pipe::close_read_end(*pipe) {
                    crate::epoll::forget(crate::epoll::Source::PipeRead { pipe: *pipe });
                }
            }
            Self::PipeWrite { pipe, .. } => {
                if crate::pipe::close_write_end(*pipe) {
                    crate::epoll::forget(crate::epoll::Source::PipeWrite { pipe: *pipe });
                }
            }
            Self::Socket {
                state: SocketState::Stream { conn, side },
                ..
            } => {
                if crate::socket::close_end(*conn, *side) {
                    crate::epoll::forget(crate::epoll::Source::Stream {
                        conn: *conn,
                        side: *side as u8,
                    });
                }
            }
            Self::Socket {
                state: SocketState::Listener { listener },
                ..
            } => {
                if crate::socket::close_listener(*listener) {
                    crate::epoll::forget(crate::epoll::Source::Listener {
                        listener: *listener,
                    });
                }
            }
            Self::Shm { shm, .. } => crate::shm::detach(*shm),
            // **画面の fd を手放したら図形モードから抜ける（`ADR-0066` の Y-c）。** **プロセスが
            // 終われば表ごと解放されるので、`close` を忘れて落ちたプログラムでも文字の画面へ戻る。**
            // **`/dev/fb0` で開いていたなら、最後に 1 回転送してから抜ける**（2026-10-07。`ADR-0083`）。
            Self::Screen => crate::console::close_screen_fd(),
            // **`flock` のロックは `close` で放す**（`ADR-0087`。プロセスの終わりも fd の表の `Drop` からここへ来る）。
            Self::Regular { lock, .. } => crate::flock::release_on_close(*lock),
            // **eventfd は参照を数える**（2026-10-19）。最後のコピーで空ける。
            Self::EventFd { id, .. } => crate::eventfd::detach(*id),
            Self::TimerFd { id, .. } => crate::timerfd::detach(*id),
            // **epoll も参照を数える**（最後のコピーで空け、この epoll を指す項目を外す）。
            Self::Epoll { id } => crate::epoll::detach(*id),
            // **入力の fd も参照を数える**（最後のコピーで、その開いた分を指す epoll の項目だけを外す）。
            Self::Input { open } => crate::input::detach_handle(*open),
            Self::Socket {
                state: SocketState::Unbound,
                ..
            }
            | Self::Terminal { .. } => {}
        }
    }

    /// 入力の生イベントの fd か（`ADR-0066` の Y-a）。
    pub fn is_input(&self) -> bool {
        matches!(self, Self::Input { .. })
    }

    /// 画面の fd か（`ADR-0066` の Y-c）。
    pub fn is_screen(&self) -> bool {
        matches!(self, Self::Screen)
    }

    /// 先頭から読む状態で開く。
    pub fn new(inode: Inode) -> Self {
        Self::Regular {
            inode,
            offset: 0,
            writable: false,
            lock: 0,
        }
    }

    /// 書き込みで開く（zi-c。`O_WRONLY|O_TRUNC` の形だけがここへ来る）。
    ///
    /// **`inode` は open 時点のコピーである。** 切った後の大きさ（0）とは
    /// 食い違うが、**書きで開いた fd は読まない**（read は `-EBADF`）ので、
    /// 位置の飽和（`advance` が `i_size` で切る形）に使われることは無い。
    pub fn writable(inode: Inode) -> Self {
        Self::Regular {
            inode,
            offset: 0,
            writable: true,
            lock: 0,
        }
    }

    /// 書き込みで開いたか。**端末は偽である**（あちらは常に書ける）。
    pub fn is_writable_file(&self) -> bool {
        matches!(self, Self::Regular { writable: true, .. })
    }

    /// 端末。
    pub fn terminal() -> Self {
        Self::Terminal { errors: false }
    }

    /// 端末か。
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Terminal { .. })
    }

    /// エラーの出口か（ADR-0046）。**端末でなければ偽である。**
    pub fn is_error_terminal(&self) -> bool {
        matches!(self, Self::Terminal { errors: true })
    }

    /// 実体。**端末とパイプには無い。**
    pub fn inode(&self) -> Option<&Inode> {
        match self {
            Self::Regular { inode, .. } => Some(inode),
            Self::Terminal { .. }
            | Self::PipeRead { .. }
            | Self::PipeWrite { .. }
            | Self::Socket { .. }
            | Self::Shm { .. }
            | Self::Input { .. }
            | Self::Screen
            | Self::EventFd { .. }
            | Self::TimerFd { .. }
            | Self::Epoll { .. } => None,
        }
    }

    /// 次に読む位置（バイト）。**端末とパイプは 0 である。**
    pub fn offset(&self) -> u64 {
        match self {
            Self::Regular { offset, .. } | Self::Shm { offset, .. } => *offset,
            Self::Terminal { .. }
            | Self::PipeRead { .. }
            | Self::PipeWrite { .. }
            | Self::Socket { .. }
            | Self::Input { .. }
            | Self::Screen
            | Self::EventFd { .. }
            | Self::TimerFd { .. }
            | Self::Epoll { .. } => 0,
        }
    }

    /// 位置を進める。**`i_size` を越えない**ように飽和させる。
    ///
    /// **越えさせない理由は算術である。** 位置が `i_size` を越えると、
    /// 「残り = `i_size` - 位置」が桁借りする。**`common::ext2` が線2 として
    /// 守っているのと同じ形を、こちら側でも閉じておく。**
    pub fn advance(&mut self, bytes: u64) {
        if let Self::Regular { inode, offset, .. } = self {
            *offset = offset.saturating_add(bytes).min(inode.size());
        }
    }

    /// 位置を直に置く（`lseek` 相当）。**通常のファイルは長さで止め、memfd は止めない**（2026-11-30。memfd は Linux と同じく
    /// 終わりより先も指せる。読めば 0 バイト、書けばそこまで伸びる）。
    pub fn seek_to(&mut self, to: u64) {
        match self {
            Self::Regular { inode, offset, .. } => *offset = to.min(inode.size()),
            Self::Shm { offset, .. } => *offset = to,
            _ => {}
        }
    }

    /// memfd なら、共有メモリの添字と今の位置（2026-11-30。`read`・`write` が使う）。
    pub fn shm_parts(&self) -> Option<(u8, u64)> {
        match *self {
            Self::Shm { shm, offset } => Some((shm, offset)),
            _ => None,
        }
    }

    /// パイプの書き端か（2026-11-30。`read` が `-EBADF` で断る）。
    pub fn is_pipe_write_end(&self) -> bool {
        matches!(self, Self::PipeWrite { .. })
    }
}

/// ファイルディスクリプタの表が拒む理由（S10-b）。
///
/// **`errno` をここでは知らない。** 対応づけは syscall の側が持つ
/// （`common::ext2::Ext2Error` と同じ線である。**下の層を `errno` から
/// 独立に保つ**）。
/// 表が捨てられるとき、パイプの端を返す（`ADR-0063` の (b3)）。
///
/// **プロセスの終わりで表は捨てられるだけだった**（`File` は `Copy` で `Drop` を持たない）。
/// **端を返さないと、最後の書き手が閉じたことが読み手へ届かず、EOF が来ない。**
/// **読み込みに失敗した経路（遠征へ入る前に捨てる）も同じここを通る。**
///
/// **`close` で外した端は `remove` が返すので、ここでは見ない**——**外した後の欄は空である。**
impl Drop for FileTable {
    fn drop(&mut self) {
        for slot in self.slots.iter().flatten() {
            slot.release_end();
        }
    }
}

/// `SCM_RIGHTS` で渡す途中の fd（2026-11-04。`ADR-0065` の Addendum）。**運べるのは共有メモリと、パイプの読み端・書き端である。**
///
/// **渡す途中のものも、端を指すものとして数える**——`sendmsg` が置くときに [`File::duplicate`] と同じく数を 1 つ足し、
/// `recvmsg` が受け手の表へ置けば、その数を受け手の fd が引き継ぐ。受け取られずに手放されたとき（接続が閉じた、受け手の表が
/// 満杯だった、補助データの置き場が足りなかった）は、[`CarriedFd::release`] が 1 つ引く。**そのため、書き端が渡す途中に在る
/// 間は、送り手が自分の書き端を閉じても、読み手は EOF を見ない**（Linux と同じ。Linux は渡す途中の `struct file` の参照で
/// 数える）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarriedFd {
    Shm { shm: u8 },
    PipeRead { pipe: u8, nonblocking: bool },
    PipeWrite { pipe: u8, nonblocking: bool },
}

impl CarriedFd {
    /// 運べる種類なら、運ぶ形を返す（数はまだ足さない。足すのは [`CarriedFd::hold`]）。
    pub fn of(file: &File) -> Option<Self> {
        match *file {
            File::Shm { shm, .. } => Some(Self::Shm { shm }),
            File::PipeRead { pipe, nonblocking } => Some(Self::PipeRead { pipe, nonblocking }),
            File::PipeWrite { pipe, nonblocking } => Some(Self::PipeWrite { pipe, nonblocking }),
            _ => None,
        }
    }

    /// 受け手の表へ置く fd。
    pub fn into_file(self) -> File {
        match self {
            Self::Shm { shm } => File::Shm { shm, offset: 0 },
            Self::PipeRead { pipe, nonblocking } => File::PipeRead { pipe, nonblocking },
            Self::PipeWrite { pipe, nonblocking } => File::PipeWrite { pipe, nonblocking },
        }
    }

    /// 渡す途中のものとして、数を 1 つ足す（`sendmsg` が置いた後）。**足せたら真。**
    ///
    /// # 足せないことは起きない
    ///
    /// 足せないのは、相手が使われていないか、数が 0 か、数が上限に当たっているときだけである。`sendmsg` は、送り手の表にその fd が
    /// 在ることを確かめてから（`syscall` の `carried_fd_of`）、BKL を放さずにここを呼ぶので、相手は生きていて、数は送り手の fd の
    /// 分の 1 以上ある。パイプの端の数は `u16` で、指せるものの数の上限 [`MAX_END_HOLDERS`]（渡す途中の分を含む）が 65,535 を越えない
    /// ことをコンパイルの時に確かめている。共有メモリの数は `u32` である。**それでも偽なら、呼び手が名前のある `[ERROR]` の行を
    /// 出す**——数が実際より少ないと、書き手が残っているのに読み手が EOF を見る、使っている端を早く片付ける、という形で後から
    /// 出るので、その場で見えるようにする。
    ///
    /// 破壊テスト (2026-11-04, carried-pipe-end-not-counted-test): パイプの端は数を足さずに真を返す。**送り手が自分の書き端を閉じた
    /// 所で、渡す途中の書き端が在るのに読み手が EOF を見る。**
    pub fn hold(self) -> bool {
        if cfg!(feature = "carried-pipe-end-not-counted-test") && !matches!(self, Self::Shm { .. })
        {
            return true;
        }
        match self {
            Self::Shm { shm } => crate::shm::attach(shm),
            Self::PipeRead { pipe, .. } => crate::pipe::attach_read_end(pipe),
            Self::PipeWrite { pipe, .. } => crate::pipe::attach_write_end(pipe),
        }
    }

    /// 受け取られなかった渡す途中のものを手放す（数を 1 つ引く。最後の 1 つなら、パイプの端を閉じ・共有メモリを返す）。
    pub fn release(self) {
        if cfg!(feature = "carried-pipe-end-not-counted-test") && !matches!(self, Self::Shm { .. })
        {
            return;
        }
        self.into_file().release_end();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileTableError {
    /// 空きが無い（Linux なら `EMFILE`）。
    NoFreeDescriptor,
    /// その番号は開いていない、または範囲外（Linux なら `EBADF`）。
    BadDescriptor(usize),
}

/// 1 プロセス分のファイルディスクリプタの表（Linux の `files_struct`）。
///
/// # プロセスごとに持つ
///
/// **表はプロセスの持ち物である**（`docs/roadmap.md` の S10-b の棚卸し）。
/// **同時に生きているプロセスは 1 つではない**——**S11 の入れ子の `spawn` で親と子が並び、
/// W1-c-4 で 2 本が同時に走る。** **以前ここは「今 1 つ」と書いていた。** **グローバルに 1 つ
/// 置かなかったので、作り直しは要らなかった。** 固定配列なので、プロセスごとにしても費用は同じである。
///
/// # 番号は最小の空きを返す
///
/// **POSIX がそう規定している**（`open` は使われていない最小の番号を返す）。
/// **外から見える形なので Linux に合わせる。**
///
/// # 0・1・2 を予約しない
///
/// **stdin/stdout/stderr は存在しない。** 予約すると「開いていない番号が使える」
/// 形になり、**表の不変条件（`Some` の番号だけが有効）が緩む。**
/// **Linux でもカーネルが予約しているわけではなく、`init` が開いた結果である。**
#[derive(Debug)]
pub struct FileTable {
    slots: [Option<File>; MAX_OPEN_FILES],
    /// これまでに開いた本数（累計。閉じても減らない）。
    ///
    /// # なぜ「今開いている本数」だけでは足りないか
    ///
    /// **最後に全部閉じたプロセスと、一度も開かなかったプロセスは、
    /// 今開いている本数では区別が付かない**（どちらも 0 である）。
    /// **判定行が「表が動いた」を主張するには、累計が要る。**
    opened: usize,
    /// `FD_CLOEXEC` の印（ビット `fd`。2026-10-20）。**持って答えるだけである**——`exec` が無いので、閉じる場面が無い。立てるのは
    /// `fcntl(F_SETFD)`・`F_DUPFD_CLOEXEC` と、作るときの `*_CLOEXEC`（`open`・`socket`・`accept4`・eventfd・timerfd・epoll・
    /// memfd・`recvmsg` で受け取った fd）で、置く・閉じるときに下ろす（`ADR-0065` の 2026-10-20 の Addendum）。
    cloexec: u32,
}

// `cloexec` は fd ごとに 1 ビットなので、表の大きさは 32 までである（2026-10-23 に `u16` から広げた）。
const _: () = assert!(MAX_OPEN_FILES <= u32::BITS as usize);

impl Default for FileTable {
    fn default() -> Self {
        Self::new()
    }
}

impl FileTable {
    /// [`Self::new`] の表を、コンパイルの時に組んだもの（2026-10-23）。**実行の時に表を作る所は、これを使う**——`new` を呼ぶと、
    /// デバッグのビルドでは、組みかけの表と戻り値の表がカーネルのスタックに載る。定数なら、置き先へ直にコピーされる。
    pub const INITIAL: Self = Self::new();

    /// 0 / 1 / 2 が端末で、それ以外は空の表（S11-10）。
    ///
    /// # 予約する形へ変えた
    ///
    /// **S10-b では予約しないと決めていた**——「予約すると『開いていない番号が
    /// 使える』形になり、表の不変条件（`Some` の番号だけが有効）が緩む」。
    /// **その懸念は、端末を表の中身として置くことで消える**——
    /// **0 / 1 / 2 は `Some` であり、開いている。**
    ///
    /// **`init` が開く形（Linux）は採らない。** **開く相手が無い**——
    /// デバイスノードを置く仕組みが無く、`/dev/console` はイメージに存在しない。
    /// **存在しないパスを特別扱いするほうが、番号を据えるより見えにくい。**
    ///
    /// **`docs/roadmap.md` が「予約するか、シェルが自分で開くか」と書いた判断は、
    /// ここで前者に決まった。**
    pub const fn new() -> Self {
        let mut slots = [None; MAX_OPEN_FILES];
        slots[STDIN_FD] = Some(File::Terminal { errors: false });
        slots[STDOUT_FD] = Some(File::Terminal { errors: false });
        // **2 番だけがエラーの出口である（ADR-0046）。**
        slots[STDERR_FD] = Some(File::Terminal { errors: true });
        Self {
            slots,
            opened: 0,
            cloexec: 0,
        }
    }

    /// `other` と中身を入れ替える（2026-10-23）。**欄ごとに入れ替える**——`core::mem::swap` で表ごと入れ替えると、デバッグの
    /// ビルドでは表 1 つ分の一時がカーネルのスタックに載る。**分解して書いてあるので、欄を足すとここがコンパイルで止まる。**
    pub fn swap_with(&mut self, other: &mut Self) {
        let Self {
            slots,
            opened,
            cloexec,
        } = self;
        let Self {
            slots: other_slots,
            opened: other_opened,
            cloexec: other_cloexec,
        } = other;
        slots.swap_with_slice(other_slots);
        core::mem::swap(opened, other_opened);
        core::mem::swap(cloexec, other_cloexec);
    }

    /// 最小の空き番号へ置き、その番号を返す。**端末の 3 つは埋まっているので、
    /// 最初の `open` は 3 を返す**（Linux と同じ）。`FD_CLOEXEC` の印は持たない。
    pub fn insert(&mut self, file: File) -> Result<usize, FileTableError> {
        self.insert_at_or_above_with_cloexec(file, 0, false)
    }

    /// 最小の空き番号へ置き、`cloexec` なら `FD_CLOEXEC` の印も立てる（2026-10-20。`O_CLOEXEC`・`SOCK_CLOEXEC` などで作る fd）。
    /// **印は置けた番号にだけ立てるので、置いた後に失敗する道は無い。**
    pub fn insert_with_cloexec(
        &mut self,
        file: File,
        cloexec: bool,
    ) -> Result<usize, FileTableError> {
        self.insert_at_or_above_with_cloexec(file, 0, cloexec)
    }

    /// `at` 以上の最小の空き番号へ置き、その番号を返す（`fcntl` の `F_DUPFD`。2026-10-06）。`FD_CLOEXEC` の印は持たない。
    pub fn insert_at_or_above(&mut self, file: File, at: usize) -> Result<usize, FileTableError> {
        self.insert_at_or_above_with_cloexec(file, at, false)
    }

    /// `at` 以上の最小の空き番号へ置き、`cloexec` なら `FD_CLOEXEC` の印も立てる（`F_DUPFD_CLOEXEC`。2026-10-20）。
    pub fn insert_at_or_above_with_cloexec(
        &mut self,
        file: File,
        at: usize,
        cloexec: bool,
    ) -> Result<usize, FileTableError> {
        if at >= self.slots.len() {
            return Err(FileTableError::BadDescriptor(at));
        }
        for (fd, slot) in self.slots.iter_mut().enumerate().skip(at) {
            if slot.is_none() {
                *slot = Some(file);
                self.opened = self.opened.saturating_add(1);
                if cloexec {
                    self.cloexec |= 1 << fd;
                } else {
                    self.cloexec &= !(1 << fd);
                }
                return Ok(fd);
            }
        }
        Err(FileTableError::NoFreeDescriptor)
    }

    /// 空いた番号の数（`pipe2` が 2 つの端を置く前に見る。2026-11-04）。
    pub fn free_slots(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_none()).count()
    }

    /// 空いた番号が 1 つでも在るか（`accept4` が待ち行列から取る前に見る。2026-11-03。`ADR-0091` の Addendum）。
    /// `open` も、作る・切る前に見る（2026-11-30）。
    pub fn has_free_slot(&self) -> bool {
        self.slots.iter().any(Option::is_none)
    }

    /// 番号を閉じる。**開いていない番号は拒む。**
    pub fn remove(&mut self, fd: usize) -> Result<File, FileTableError> {
        let file = self
            .slots
            .get_mut(fd)
            .and_then(Option::take)
            .ok_or(FileTableError::BadDescriptor(fd))?;
        self.cloexec &= !(1 << fd);
        Ok(file)
    }

    /// `FD_CLOEXEC` の印を立てるか下ろす（`fcntl(F_SETFD)`。2026-10-20）。**開いていない番号は拒む。**
    pub fn set_cloexec(&mut self, fd: usize, on: bool) -> Result<(), FileTableError> {
        self.get(fd)?;
        if on {
            self.cloexec |= 1 << fd;
        } else {
            self.cloexec &= !(1 << fd);
        }
        Ok(())
    }

    /// `FD_CLOEXEC` の印が立っているか（`fcntl(F_GETFD)`。2026-10-20）。**開いていない番号は拒む。**
    pub fn cloexec(&self, fd: usize) -> Result<bool, FileTableError> {
        self.get(fd)?;
        Ok(self.cloexec & (1 << fd) != 0)
    }

    /// 番号を引く。
    pub fn get(&self, fd: usize) -> Result<&File, FileTableError> {
        self.slots
            .get(fd)
            .and_then(Option::as_ref)
            .ok_or(FileTableError::BadDescriptor(fd))
    }

    /// 番号を引いて書き換える（位置を進める側が使う）。
    pub fn get_mut(&mut self, fd: usize) -> Result<&mut File, FileTableError> {
        self.slots
            .get_mut(fd)
            .and_then(Option::as_mut)
            .ok_or(FileTableError::BadDescriptor(fd))
    }

    /// その番号の中身を差し替える（`ADR-0063` の (b3)）。**前の中身を返す。**
    ///
    /// **`a | b` の子の 0 と 1 をパイプの端にするのに使う。** **端末の 3 つは `new` が
    /// 据えているので、差し替える形になる**——**前の中身がパイプの端なら返す**
    /// （据える側は端末しか差し替えないが、形として閉じる）。
    pub fn replace(&mut self, fd: usize, file: File) -> Option<File> {
        let slot = self.slots.get_mut(fd)?;
        let previous = slot.replace(file);
        self.cloexec &= !(1 << fd);
        if let Some(previous) = previous {
            previous.release_end();
        }
        previous
    }

    /// ソケットの状態を進める（`bind`・`connect`。2026-10-19）。**待たない印はそのまま残す。** ソケットでなければ偽。
    ///
    /// **以前は [`FileTable::replace`] で fd ごと差し替えていた**——印を持つようになったので、差し替えると印が消える。
    /// 前の状態は `Unbound` で、手放す端が無いので、その場で書き換えても同じである。
    pub fn set_socket_state(&mut self, fd: usize, new_state: SocketState) -> bool {
        match self.slots.get_mut(fd).and_then(Option::as_mut) {
            Some(File::Socket { state, .. }) => {
                *state = new_state;
                true
            }
            _ => false,
        }
    }

    /// 待たない印を立てるか下ろす（`fcntl(F_SETFL)`・`ioctl(FIONBIO)`。2026-10-19）。**印を持つのはソケット・eventfd・timerfd である。**
    ///
    /// **印を持たない種類なら何も変えず、その種類の名前を返す**（呼び手が「受けて無視した」行を出す）。無い fd は失敗。
    pub fn set_nonblocking(
        &mut self,
        fd: usize,
        on: bool,
    ) -> Result<Option<&'static str>, FileTableError> {
        match self.get_mut(fd)? {
            File::Socket { nonblocking, .. }
            | File::EventFd { nonblocking, .. }
            | File::TimerFd { nonblocking, .. }
            | File::PipeRead { nonblocking, .. }
            | File::PipeWrite { nonblocking, .. } => {
                *nonblocking = on;
                Ok(None)
            }
            other => Ok(Some(other.kind_name())),
        }
    }

    /// 開いている本数。**判定行に出す。**
    ///
    /// # 端末は数えない（S11-10）
    ///
    /// **0 / 1 / 2 は最初から在り、閉じられることを想定していない。**
    /// **数えると、判定行の「開いたまま戻ったものが何本あるか」が
    /// 常に 3 から始まる**——**主張したいのは「このプロセスが開いて閉じ忘れた本数」
    /// である。**
    pub fn open_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| matches!(slot, Some(file) if !file.is_terminal()))
            .count()
    }

    /// これまでに開いた本数（累計）。**判定行に出す。**
    ///
    /// **0 なら、このプロセスは 1 度も開いていない。**
    pub fn opened_total(&self) -> usize {
        self.opened
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `FD_CLOEXEC` の印は fd ごとに持ち、置く・閉じるときに下ろす（2026-10-20）。開いていない番号は拒む。
    #[test]
    fn the_cloexec_mark_follows_the_descriptor() {
        let mut table = FileTable::new();
        let fd = table.insert(File::new(inode(7, 1, REGULAR))).unwrap();
        assert_eq!(table.cloexec(fd), Ok(false));
        table.set_cloexec(fd, true).unwrap();
        assert_eq!(table.cloexec(fd), Ok(true));
        assert_eq!(
            table.cloexec(STDIN_FD),
            Ok(false),
            "another descriptor keeps its own mark"
        );
        table.remove(fd).unwrap();
        assert!(table.cloexec(fd).is_err());
        let again = table.insert(File::new(inode(8, 1, REGULAR))).unwrap();
        assert_eq!(again, fd);
        assert_eq!(
            table.cloexec(again),
            Ok(false),
            "a reused number starts without the mark"
        );
        assert!(table.set_cloexec(MAX_OPEN_FILES - 1, true).is_err());
    }

    /// 空きの有無は、最後の 1 つが埋まった所で偽になり、1 つ閉じると真に戻る（2026-11-03）。
    #[test]
    fn a_free_slot_is_seen_until_the_last_one_is_taken() {
        let mut table = FileTable::new();
        for number in STDERR_FD + 1..MAX_OPEN_FILES {
            assert!(table.has_free_slot());
            table
                .insert(File::new(inode(number as u32, 1, REGULAR)))
                .unwrap();
        }
        assert!(!table.has_free_slot());
        assert_eq!(table.free_slots(), 0);
        assert_eq!(
            table.insert(File::new(inode(99, 1, REGULAR))),
            Err(FileTableError::NoFreeDescriptor)
        );
        table.remove(STDERR_FD + 1).unwrap();
        assert!(table.has_free_slot());
        assert_eq!(table.free_slots(), 1);
    }

    /// 渡す途中の形は、種類と待たない印を保ったまま fd へ戻る。運べない種類は形を持たない（2026-11-04）。
    #[test]
    fn a_carried_fd_keeps_its_kind_and_its_nonblocking_mark() {
        for file in [
            File::Shm { shm: 3, offset: 0 },
            File::PipeRead {
                pipe: 1,
                nonblocking: true,
            },
            File::PipeWrite {
                pipe: 2,
                nonblocking: false,
            },
        ] {
            assert_eq!(CarriedFd::of(&file).map(CarriedFd::into_file), Some(file));
        }
        assert_eq!(CarriedFd::of(&File::terminal()), None);
        assert_eq!(CarriedFd::of(&File::Screen), None);
    }

    /// 試験用の inode。**ext2 のイメージを組み立てずに作る**（表の論理だけを見る）。
    fn inode(number: u32, size: u64, mode: u16) -> Inode {
        Inode::from_ext2(ext2::Inode {
            number,
            mode,
            size,
            links_count: 1,
            blocks_512: size.div_ceil(512) as u32,
            blocks: [0; ext2::INODE_BLOCK_COUNT],
        })
    }

    /// 通常ファイルの `i_mode`。
    const REGULAR: u16 = 0o100_644;
    /// ディレクトリの `i_mode`。
    const DIRECTORY: u16 = 0o040_755;

    /// 表そのものの大きさ。**固定配列なので、これが常に占める量である。**
    ///
    /// **判断の材料として測っておく**（`MAX_OPEN_FILES` の doc）。
    /// **ここが落ちたら、`File` の中身が増えたということである。**
    /// **開いた向きの目印（zi-c）。** 読みで開けば偽、書きで開けば真。
    /// 端末は偽である（あちらは常に書ける——向きの概念が無い）。
    #[test]
    fn the_writable_mark_follows_how_the_file_was_opened() {
        let target = inode(12, 18, REGULAR);
        assert!(!File::new(target).is_writable_file());
        assert!(File::writable(target).is_writable_file());
        assert!(!File::terminal().is_writable_file());
    }

    #[test]
    fn the_table_is_small_enough_to_live_inside_a_process() {
        // `File` = ext2 の inode（`i_block` の 60 バイトを含む）+ 位置 + 判別子。
        //
        // **S11-10 で 88 から 96 へ増えた。** `File` が列挙になり、
        // **端末と実体を区別する判別子が入った**（`Terminal` は中身を持たないので、
        // 大きさを決めているのは `Regular` のほうである）。
        assert_eq!(core::mem::size_of::<File>(), 96);
        // **`Option` は増やさない。** 列挙になったことで**空き表現ができた**
        // ——判別子の使っていない値を `None` に使える。**スロット 1 つは 96 バイトのまま
        // である**（S11-10 の前は 88 + 8 = 96 だった）。
        assert_eq!(core::mem::size_of::<Option<File>>(), 96);
        // 表はスロット [`MAX_OPEN_FILES`] 個 + 累計のカウンタ 8 バイト + `FD_CLOEXEC` の印（2026-10-20。2026-10-23 から `u32` で、
        // 詰め物で 8 バイト）である。
        assert_eq!(
            core::mem::size_of::<FileTable>(),
            96 * MAX_OPEN_FILES + 2 * core::mem::size_of::<usize>()
        );
        // **4 KiB を超えない。** 超えると `deferred-decisions.md` の
        // 「大きなスタック配列とガード幅」の解禁条件に当たる。
        assert!(core::mem::size_of::<FileTable>() < 4096);
    }

    /// **一度も開いていないことと、開いて全部閉じたことは区別が付く。**
    #[test]
    fn the_running_total_separates_never_opened_from_all_closed() {
        let mut untouched = FileTable::new();
        assert_eq!(untouched.open_count(), 0);
        assert_eq!(untouched.opened_total(), 0);

        let fd = untouched.insert(File::new(inode(18, 18, REGULAR))).unwrap();
        untouched.remove(fd).unwrap();
        assert_eq!(untouched.open_count(), 0, "nothing is open any more");
        assert_eq!(untouched.opened_total(), 1, "but the table did move");
    }

    /// **新しい表には端末が 3 つ在り、ファイルは 1 つも無い（S11-10）。**
    #[test]
    fn a_new_table_holds_the_three_terminals_and_no_files() {
        let table = FileTable::new();
        assert_eq!(table.open_count(), 0, "terminals are not counted");
        assert_eq!(table.opened_total(), 0);
        assert!(table.get(STDIN_FD).unwrap().is_terminal());
        assert!(table.get(STDOUT_FD).unwrap().is_terminal());
        assert!(table.get(STDERR_FD).unwrap().is_terminal());
        // **エラーの出口は 2 番だけである（ADR-0046）。**
        assert!(!table.get(STDIN_FD).unwrap().is_error_terminal());
        assert!(!table.get(STDOUT_FD).unwrap().is_error_terminal());
        assert!(table.get(STDERR_FD).unwrap().is_error_terminal());
        assert_eq!(table.get(3), Err(FileTableError::BadDescriptor(3)));
    }

    /// **入れ替えると、欄・累計・`FD_CLOEXEC` の印がそろって入れ替わり、もう 1 度入れ替えると元に戻る**（2026-10-23）。
    #[test]
    fn swapping_twice_puts_both_tables_back() {
        let mut process = FileTable::INITIAL;
        let fd = process
            .insert_with_cloexec(File::new(inode(21, 1, REGULAR)), true)
            .unwrap();
        let mut current = FileTable::new();

        process.swap_with(&mut current);
        assert_eq!(process.open_count(), 0);
        assert_eq!(process.opened_total(), 0);
        assert_eq!(process.get(fd), Err(FileTableError::BadDescriptor(fd)));
        assert_eq!(current.open_count(), 1);
        assert_eq!(current.opened_total(), 1);
        assert_eq!(current.cloexec(fd), Ok(true));

        process.swap_with(&mut current);
        assert_eq!(process.open_count(), 1);
        assert_eq!(process.cloexec(fd), Ok(true));
        assert_eq!(current.open_count(), 0);
        assert_eq!(current.get(fd), Err(FileTableError::BadDescriptor(fd)));
    }

    /// **最小の空き番号を返す**（POSIX と同じ）。**端末の 3 つは埋まっている。**
    #[test]
    fn descriptors_are_handed_out_lowest_first() {
        let mut table = FileTable::new();
        for expected in 3..7 {
            let fd = table
                .insert(File::new(inode(10 + expected, 1, REGULAR)))
                .unwrap();
            assert_eq!(fd as u32, expected);
        }
        // 途中を閉じると、次はそこが返る。**「最後の次」ではない。**
        table.remove(4).unwrap();
        assert_eq!(table.insert(File::new(inode(99, 1, REGULAR))).unwrap(), 4);
        assert_eq!(table.open_count(), 4);
    }

    /// **0・1・2 は端末である（S11-10）。** 最初に開いたものは 3 を取る。
    #[test]
    fn the_first_open_takes_descriptor_three() {
        let mut table = FileTable::new();
        assert_eq!(
            table.insert(File::new(inode(2, 4096, DIRECTORY))).unwrap(),
            3
        );
    }

    #[test]
    fn the_table_fills_up_and_says_so() {
        let mut table = FileTable::new();
        // **端末の 3 つを引いた本数しか入らない（S11-10）。**
        for _ in 0..MAX_OPEN_FILES - 3 {
            table.insert(File::new(inode(1, 1, REGULAR))).unwrap();
        }
        assert_eq!(table.open_count(), MAX_OPEN_FILES - 3);
        assert_eq!(
            table.insert(File::new(inode(1, 1, REGULAR))),
            Err(FileTableError::NoFreeDescriptor)
        );
    }

    /// 開いていない番号と範囲外の番号は、どちらも拒む。
    #[test]
    fn unopened_and_out_of_range_descriptors_are_refused() {
        let mut table = FileTable::new();
        let fd = table.insert(File::new(inode(7, 1, REGULAR))).unwrap();
        table.remove(fd).unwrap();

        for bad in [fd, MAX_OPEN_FILES, MAX_OPEN_FILES + 1, usize::MAX] {
            assert_eq!(table.get(bad), Err(FileTableError::BadDescriptor(bad)));
            assert_eq!(
                table.get_mut(bad).err(),
                Some(FileTableError::BadDescriptor(bad))
            );
            assert_eq!(
                table.remove(bad).err(),
                Some(FileTableError::BadDescriptor(bad))
            );
        }
    }

    /// **同じ実体を 2 回開くと、位置は 2 つある。**
    #[test]
    fn two_descriptors_on_one_inode_keep_separate_offsets() {
        let mut table = FileTable::new();
        let target = inode(18, 18, REGULAR);
        let first = table.insert(File::new(target)).unwrap();
        let second = table.insert(File::new(target)).unwrap();

        table.get_mut(first).unwrap().advance(8);
        assert_eq!(table.get(first).unwrap().offset(), 8);
        assert_eq!(table.get(second).unwrap().offset(), 0);
        assert_eq!(
            table.get(first).unwrap().inode().unwrap().number(),
            table.get(second).unwrap().inode().unwrap().number()
        );
    }

    /// 位置は `i_size` を越えない。**越えると「残り」の引き算が桁借りする。**
    #[test]
    fn the_offset_never_passes_the_end_of_the_file() {
        let mut file = File::new(inode(18, 18, REGULAR));
        file.advance(10);
        assert_eq!(file.offset(), 10);
        file.advance(1_000);
        assert_eq!(file.offset(), 18, "saturates at i_size");
        file.advance(u64::MAX);
        assert_eq!(file.offset(), 18, "no wrap-around");

        file.seek_to(3);
        assert_eq!(file.offset(), 3);
        file.seek_to(u64::MAX);
        assert_eq!(file.offset(), 18);
    }

    /// 種別は ext2 の inode がそのまま答える。
    #[test]
    fn the_kind_comes_straight_from_the_ext2_inode() {
        let directory = inode(2, 4096, DIRECTORY);
        assert!(directory.is_directory());
        assert!(!directory.is_regular_file());

        let file = inode(18, 18, REGULAR);
        assert!(file.is_regular_file());
        assert!(!file.is_directory());
        assert_eq!(file.number(), 18);
        assert_eq!(file.size(), 18);
        assert_eq!(file.mode(), REGULAR);
        assert_eq!(file.links_count(), 1);
    }
}
