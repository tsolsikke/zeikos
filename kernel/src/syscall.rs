//! システムコール（`int 0x80` と `syscall` 命令）の入口（M5-f-1）。
//!
//! ADR-0020 のとおり、レジスタ規約は Linux に合わせる。**番号と 6 つの引数を入口の文脈から読み、戻り値を書き戻すのは
//! [`crate::abi::linux::x86_64`] である**（レジスタの形。`ADR-0071` の決定 1 の 2 で分けた。2026-09-30）。この入口は、
//! 読んだ番号と引数で振り分け、戻り値をあちらへ渡す。失敗は `-errno` で返す。
//!
//! # 入口の機構
//!
//! ベクタ 0x80 の IDT ゲートを DPL=3 の割り込みゲートにし、[`crate::arch::x86_64::idt`] の
//! `zeikos_syscall_stub` へ向ける。スタブは IRQ スタイルの復元経路をコピーした
//! `zeikos_syscall_common` へ jmp し、GPR 15 本を退避して `syscall_entry` を
//! 呼ぶ。Ring 3 からの `int 0x80` は特権変化（3→0）なので、CPU が TSS.RSP0 の
//! スタックへ自動で切り替える（M5-c/d で更新している RSP0 がここで効く）。
//!
//! `syscall` 命令の入口は [`crate::arch::x86_64::system_call_entry`] にある（2026-10-04）。スタブが同じ TSS の RSP0 へ
//! 切り替え、SFMASK で IF=0 にして入り、同じ `zeikos_syscall_common` へ合流する。だから、ここから先の「IF=0 で入る」
//! 根拠は、どちらの入口でも同じである。
//!
//! `irq_entry` とは経路を分けてある。本番 IRQ 経路へ「ソフトウェア割り込みか」の
//! 分岐を足さない方針（ADR-0018 Addendum 3）と揃え、戻り値の RAX 書き戻しという
//! syscall 固有の振る舞いを IRQ 側へ持ち込まないためである。
//!
//! # M5-f-1 の範囲
//!
//! ディスパッチャは検証用の probe システムコール 1 つだけを持つ（M5-f-1-2）。
//! probe は 6 引数と番号を静的領域へ記録し、既知の戻り値 [`PROBE_RETURN`] を返す。
//! これにより「6 引数が規約どおり届き、戻り値が RAX で Ring 3 へ返る」ことを実証
//! する。ユーザーポインタを取るシステムコールは後の段階（M5-f-2）で足す。
//!
//! # 破壊テストの feature（M5-f-1-2）
//!
//! - `syscall-test-gate-dpl0`: ゲートを DPL=0 にする（[`crate::arch::x86_64::idt`] 側）。Ring 3 から
//!   の `int 0x80` がゲート DPL<CPL で #GP になり、`syscall_entry` に到達しない。
//!
//! **第 4 引数を RCX から読む `syscall-test-arg4-rcx` と、戻り値の書き戻しを落とす `syscall-test-drop-retval` は、
//! レジスタの形と一緒に [`crate::abi::linux::x86_64`] にある。**

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use common::addr::{DirectMap, PhysAddr};

use crate::abi::linux::x86_64::SYS_CLOCK_NANOSLEEP;
use crate::abi::linux::x86_64::SYS_CLOCK_SETTIME;
use crate::abi::linux::x86_64::{
    stat_bytes, ARCH_GET_FS, ARCH_GET_GS, ARCH_SET_FS, ARCH_SET_GS, STAT_LEN, SYS_ACCEPT,
    SYS_ACCEPT4, SYS_ARCH_PRCTL, SYS_BIND, SYS_BRK, SYS_CLOCK_GETTIME, SYS_CLONE, SYS_CLOSE,
    SYS_CONNECT, SYS_EXIT, SYS_EXIT_GROUP, SYS_FCNTL, SYS_FLOCK, SYS_FSTAT, SYS_FTRUNCATE,
    SYS_FUTEX, SYS_GETCWD, SYS_GETDENTS64, SYS_GETPID, SYS_GETRANDOM, SYS_GETTID, SYS_IOCTL,
    SYS_LISTEN, SYS_LSEEK, SYS_MADVISE, SYS_MEMFD_CREATE, SYS_MKDIR, SYS_MMAP, SYS_MPROTECT,
    SYS_MREMAP, SYS_MUNMAP, SYS_NANOSLEEP, SYS_OPEN, SYS_PIPE, SYS_PIPE2, SYS_POLL, SYS_PRCTL,
    SYS_PRLIMIT64, SYS_READ, SYS_READLINK, SYS_READV, SYS_RECVFROM, SYS_RECVMSG, SYS_RMDIR,
    SYS_RT_SIGACTION, SYS_RT_SIGPROCMASK, SYS_SCHED_YIELD, SYS_SENDMSG, SYS_SENDTO,
    SYS_SET_TID_ADDRESS, SYS_SIGALTSTACK, SYS_SOCKET, SYS_STAT, SYS_TKILL, SYS_UNAME, SYS_UNLINK,
    SYS_WRITE, SYS_WRITEV,
};
use crate::abi::linux::x86_64::{
    SYS_EPOLL_CREATE, SYS_EPOLL_CREATE1, SYS_EPOLL_CTL, SYS_EPOLL_PWAIT, SYS_EPOLL_WAIT,
    SYS_EVENTFD, SYS_EVENTFD2, SYS_PPOLL, SYS_TIMERFD_CREATE, SYS_TIMERFD_GETTIME,
    SYS_TIMERFD_SETTIME,
};
use crate::abi::linux::{
    cmsg_one_fd_bytes, dirent64_record, dirent64_record_len, fb_fix_screeninfo_bytes,
    fb_var_screeninfo_bytes, parse_cmsg_one_fd, parse_drm_clip_rect, parse_iovec, parse_msghdr,
    parse_pollfd, parse_sockaddr_un, parse_timespec, scm_one_fd_room, set_pollfd_revents,
    sockaddr_un_bytes, timespec_bytes, winsize_bytes, CmsgOneFd, Dirent64, DrmClipRect, FbBitfield,
    FbFixScreeninfo, FbVarScreeninfo, Iovec, Msghdr, Stat, Timespec, Winsize, AF_UNIX,
    CLOCK_MONOTONIC, CLOCK_REALTIME, CMSG_ONE_FD_LEN, DIRENT64_ALIGN, DIRENT64_HEADER_LEN,
    DRM_CLIP_RECT_LEN, DT_DIR, DT_REG, DT_UNKNOWN, EFD_CLOEXEC, EFD_NONBLOCK, EFD_SEMAPHORE,
    EPOLL_CLOEXEC, EPOLL_CTL_ADD, EPOLL_CTL_DEL, EPOLL_CTL_MOD, EPOLL_EVENT_LEN,
    FBIOGET_FSCREENINFO, FBIOGET_VSCREENINFO, FB_TYPE_PACKED_PIXELS, FB_VISUAL_TRUECOLOR,
    FD_CLOEXEC, FIONBIO, GRND_INSECURE, GRND_NONBLOCK, GRND_RANDOM, INPUT_EVENT_LEN, IOVEC_LEN,
    ITIMERSPEC_LEN, MAP_ANONYMOUS, MAP_FIXED, MAP_FIXED_NOREPLACE, MFD_ALLOW_SEALING, MFD_CLOEXEC,
    MFD_NAME_MAX_LEN, MSGHDR_CONTROLLEN, MSGHDR_FLAGS, MSGHDR_LEN, MSGHDR_NAMELEN,
    MSG_CMSG_CLOEXEC, MSG_CTRUNC, MSG_DONTWAIT, MSG_NOSIGNAL, O_ACCMODE, O_APPEND, O_CLOEXEC,
    O_CREAT, O_NONBLOCK, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY, POLLERR, POLLFD_LEN, POLLHUP, POLLIN,
    POLLNVAL, POLLOUT, PROT_EXEC, PROT_READ, PROT_WRITE, PR_SET_NAME, SCM_RIGHTS, SEEK_CUR,
    SEEK_END, SEEK_SET, SOCKADDR_UN_LEN, SOCK_CLOEXEC, SOCK_NONBLOCK, SOCK_STREAM, SOCK_TYPE_MASK,
    SOL_SOCKET, TFD_CLOEXEC, TFD_NONBLOCK, TFD_TIMER_ABSTIME, TIMESPEC_LEN, TIOCGWINSZ,
    WINSIZE_LEN,
};
use crate::abi::linux::{
    E2BIG, EACCES, EADDRINUSE, EAFNOSUPPORT, EAGAIN, EBADF, EBUSY, ECHILD, ECONNREFUSED, EEXIST,
    EFAULT, EFBIG, EINTR, EINVAL, EIO, EISCONN, EISDIR, ELOOP, EMFILE, ENAMETOOLONG, ENFILE,
    ENOBUFS, ENODEV, ENOENT, ENOEXEC, ENOLCK, ENOMEM, ENOSPC, ENOSYS, ENOTCONN, ENOTDIR, ENOTEMPTY,
    ENOTSOCK, ENOTTY, EPERM, EPIPE, EPROTONOSUPPORT, ERANGE, EROFS, ESPIPE, ESRCH,
};
#[cfg(feature = "linux-socket-test")]
use crate::abi::private::SYS_SLEEPS_READING;
use crate::abi::private::{
    zdiag_text_len, DETACHED_STDIN_FROM_PIPE, DETACHED_STDOUT_TO_PIPE, FBIOZPRESENT, PROBE_NUMBER,
    SPAWN_FOLDED_FLAG, SPAWN_INTERRUPTED_FLAG, SYS_CHECKSUM, SYS_CHECK_PTR, SYS_OPEN_INPUT,
    SYS_OPEN_SCREEN, SYS_SPAWN, SYS_SPAWN_DETACHED, SYS_SPAWN_WITH_PIPED_STDIN, SYS_WAIT_CHILD,
    TIOCZLOG, TIOCZTAKE, ZDIAG_LEN, ZDIAG_TEXT_OFFSET,
};
use crate::arch::x86_64::IrqContext;

/// SYS_CHECKSUM がユーザーバイトを読み込む固定カーネルバッファの大きさ。
///
/// これを超える len は -EINVAL で弾く。**意味的には「引数の値が受け付けられない」
/// のであって、ポインタ不正（EFAULT = Bad address）ではない。** S9-a より前は
/// errno が 2 つしか無く -EFAULT で代用していた。
pub const CHECKSUM_BUF_LEN: usize = 64;

/// ユーザーポインタとして受理する下限（S9-b-3-2b）。**方針である。**
///
/// # 理由が変わった。値は変わっていない
///
/// **S9-b-1 でこの値を置いた理由は、起動順の偶然だった。** ポインタ検証の battery は
/// 恒等除去より前に走るので、その時点の低位 VA にはカーネルの恒等マッピングが居る。
/// 下限を 0 にすると `0x100000`（カーネルイメージ）が範囲の検査を通ってしまい、
/// **U=1 の判定だけが拒否の根拠になる**（`validate-skip-us` の破壊テストで受理された）。
///
/// **S9-b-3-2b でウィンドウを 1 つにまとめたので、その理由は当たらなくなった。** 起動時の
/// battery が使うウィンドウは本番の空間のユーザーサブツリー（`PML4[1]` = 512 GiB 以上）で、
/// カーネルイメージはそもそもウィンドウの外である。
///
/// **それでも 0 にしない。** null 近傍を**範囲の側でも**拒む層を残す。Linux の
/// `mmap_min_addr` が低位を空けておくのと同じ向きで、**層を 1 枚減らすには
/// 減らす理由が要る。** 減らす理由が無い。
///
/// **同じ値を、違う根拠で持っている。**
pub const USER_MIN_ADDR: u64 = 0x40_0000;

/// PML4 の添字 1 つ分が覆う仮想範囲の大きさ（512 GiB）。
const SUBTREE_SPAN: u64 = 1 << 39;

/// ユーザーサブツリーの添字から、ポインタ検証のウィンドウを導く（S9-b-3-2b）。
///
/// 返すのは `[start, end)` で、`start` は [`USER_MIN_ADDR`] で床を打ってある。
///
/// # ウィンドウは 1 つである
///
/// **S9-b-1 から S9-b-3-2a までは 2 つあった**（起動時の検証用と、ユーザー
/// プログラム用）。どちらか一方に収まっていれば受理する形で、**またぐ範囲を
/// 受理しない条件を明示的に書く必要があった。**
///
/// **1 つにまとめると、その条件は消える。** またぐ範囲が受理されないのは、
/// **ウィンドウが 1 つしかないからである**（書かれた条件ではなく、構造の帰結になった）。
///
/// # ウィンドウが有限であることが、走査の停止性を与えている
///
/// 「下位半分すべて」へ広げてはならない。広げると長さの上限が消え、
/// `over-long` のような呼び出しでページ走査が何百万回もまわる。
pub const fn window_for_subtree(index: usize) -> (u64, u64) {
    let start = (index as u64) * SUBTREE_SPAN;
    let end = start + SUBTREE_SPAN;
    if start < USER_MIN_ADDR {
        (USER_MIN_ADDR, end)
    } else {
        (start, end)
    }
}

/// [`SYS_WRITE`] が記録するバイト数の上限。
pub const WRITE_BUF_LEN: usize = 64;

/// 書き込みを伴う `open` のフラグ（`O_CREAT` / `O_TRUNC` / `O_APPEND`）。
///
/// **アクセスモードが読み取りでも、これらは書き込みを要求する。**
/// **どれかが立っていたら `-EROFS` である。**
pub const O_WRITE_INTENT: u64 = O_CREAT | O_TRUNC | O_APPEND;

/// カーネルが受け取るパスの最大長（NUL を含まない。S10-b）。
///
/// # Linux の `PATH_MAX`（4096）より小さい
///
/// **イメージの中で最も長いパスは `/data/indirect-first` の 20 バイトである。**
/// 256 はその 10 倍を超える。**4096 にしない理由は置き場所である**——
/// パスは `dispatch` の中でカーネルスタックへコピーするので、
/// **4096 バイトの単一のローカル配列は `deferred-decisions.md` の
/// 「大きなスタック配列とガード幅」の解禁条件に当たる。**
///
/// # `MAX_PATH_COMPONENTS` はまだ要る
///
/// 256 バイトあれば `/a` の形で 128 要素まで書けるので、
/// **`common::ext2::MAX_PATH_COMPONENTS`（64）のほうが先に効く。**
/// **両方が意味を持っている**ので、どちらも残す
/// （あちらの doc に「どちらか一方でよい」と書いたが、**この値では一方に
/// ならなかった**）。
pub const PATH_MAX: usize = 256;

/// 子の終わり方を、[`SYS_SPAWN`] と [`SYS_WAIT_CHILD`] が返す値にする（純粋な論理。2026-09-27 に 1 通りに揃えた）。
///
/// - `exit(status)` で終わった: `status & 0xFF`（下位 8 ビット）
/// - 例外で終了処理された: [`SPAWN_FOLDED_FLAG`] ` | vector`（ベクタは 8 ビット）
/// - 外から止めた: [`SPAWN_INTERRUPTED_FLAG`]
///
/// **以前は入口ごとに形が違った。** **`SYS_SPAWN` は `SPAWN_FOLDED_FLAG | (vector << 9)` を返し、奇数のベクタが
/// [`SPAWN_INTERRUPTED_FLAG`] のビットと重なり、ベクタ 16 と 19 は `0x1FFF` を越えて `-errno` の範囲の決まり
/// （`docs/coding-standards.md` の「`-errno` の範囲と紛れない値にする」）を破っていた。** **切り離して起動した子の
/// 待ちは `SPAWN_FOLDED_FLAG | vector` だったが、終了の値を 8 ビットに切っていなかった**（`exit(256)` が終了処理と
/// 同じビットを立てる）。**どちらも、この関数の形へ揃えた。**
///
/// # Linux の `wait` の状態へ置き換える予定
///
/// **この形は私物である。** **システムコールとシグナルの段階で、Linux の `wait` の状態の形（`WIFEXITED` などで
/// 読む形）へ置き換える予定である**（`docs/deferred-decisions.md` の行）。
pub fn spawn_status(outcome: &crate::userland::SpawnOutcome) -> u64 {
    match outcome {
        crate::userland::SpawnOutcome::Exited(status) => status & 0xFF,
        crate::userland::SpawnOutcome::Folded(exception) => SPAWN_FOLDED_FLAG | (exception & 0xFF),
        crate::userland::SpawnOutcome::Interrupted => SPAWN_INTERRUPTED_FLAG,
    }
}

/// ピクセルの色の並び（`struct fb_bitfield` の `offset`）。**青・緑・赤の順に返す。**
///
/// **UEFI の `Bgr` は「バイト 0 が青」、`Rgb` は「バイト 0 が赤」である**（`PixelFormat` の doc）。
/// **リトルエンディアンの 32 ビットで読むので、バイトの位置 × 8 がビットの位置になる。**
pub const fn fb_color_offsets(bgr: bool) -> (u32, u32, u32) {
    if bgr {
        (0, 8, 16)
    } else {
        (16, 8, 0)
    }
}

/// `FBIOGET_VSCREENINFO` が返す値（`ADR-0066` の Y-c）。**引数だけで決める**（ホストで固定する）。
///
/// **ピクセルは 32 ビットで、色は 8 ビットずつである。** **仮想の大きさは見える大きさと同じ**（パンも回転も持たない）。
/// **欄の位置へ書くのは abi の `fb_var_screeninfo_bytes` である**（`ADR-0071` の決定 1 の 2 で分けた。2026-09-30）。
fn screen_var_info(width: u32, height: u32, bgr: bool) -> FbVarScreeninfo {
    let (blue, green, red) = fb_color_offsets(bgr);
    FbVarScreeninfo {
        xres: width,
        yres: height,
        xres_virtual: width,
        yres_virtual: height,
        bits_per_pixel: 32,
        red: FbBitfield {
            offset: red,
            length: 8,
        },
        green: FbBitfield {
            offset: green,
            length: 8,
        },
        blue: FbBitfield {
            offset: blue,
            length: 8,
        },
    }
}

/// `FBIOGET_FSCREENINFO` が返す値（`ADR-0066` の Y-c）。**引数だけで決める。**
///
/// **`smem_start`（物理アドレス）は 0 にする**——**合わせなかった。** **Ring 3 へ物理アドレスを出す理由が
/// 無い**（`mmap` は fd からマップするので、アドレスを知らなくてよい）。
/// **欄の位置へ書くのは abi の `fb_fix_screeninfo_bytes` である**（`ADR-0071` の決定 1 の 2 で分けた。2026-09-30）。
fn screen_fix_info(size_bytes: u32, line_length: u32) -> FbFixScreeninfo {
    let mut id = [0u8; 16];
    let name = b"zeikos-fb";
    id[..name.len()].copy_from_slice(name);
    FbFixScreeninfo {
        id,
        smem_start: 0,
        smem_len: size_bytes,
        kind: FB_TYPE_PACKED_PIXELS,
        visual: FB_VISUAL_TRUECOLOR,
        line_length,
    }
}

/// `FBIOZPRESENT` の矩形を `(x, y, 幅, 高さ)` にする（`ADR-0066` の Y-c）。**空なら `None`**（断る）。
///
/// **x2・y2 は含まない**（DRM の DIRTYFB と同じ半開区間）。**画面への切り詰めはコピーする側が行う**
/// （`Console::present`）。**欄から読むのは abi の `parse_drm_clip_rect` である**（`ADR-0071` の決定 1 の 2 で分けた。
/// 2026-09-30）。
fn clip_rect_area(rect: &DrmClipRect) -> Option<(u32, u32, u32, u32)> {
    let (x1, y1) = (u32::from(rect.x1), u32::from(rect.y1));
    let (x2, y2) = (u32::from(rect.x2), u32::from(rect.y2));
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    Some((x1, y1, x2 - x1, y2 - y1))
}
/// 実行ファイルの大きさの上限（2026-10-05 に 32 KiB から 16 MiB へ上げた）。
///
/// **以前は、載せる前に、実行ファイルの全体を静的な配列へコピーしていた。** 上限の 32 KiB は、その配列の大きさだった。
/// **いまはコピーしない**——載せる側は、イメージを「範囲を読む口」で受け、先頭の部分と、セグメントごとのページの分だけを読む
/// （`crate::userland` の `load_user_program_from`）。上限は、器の大きさではなく、受け付ける大きさの決まりである。
///
/// **16 MiB は、Linux 向けの静的リンクの実行ファイル（数 MiB）が入る大きさである。** ext2 の読み手は 2 段目の間接
/// ブロックまで読む（2026-10-19。それまでは約 4.05 MiB までだった）。3 段目を使うファイル（約 4 GiB 超）は、読む所で
/// 名前のある失敗になる（`common::ext2::FileImage`）。
pub const MAX_EXECUTABLE_SIZE: usize = 16 * 1024 * 1024;

/// [`SYS_SPAWN`] が受け取る `argv` の総バイト数の上限（NUL を含む。S11-7）。
///
/// # 本当の上限はページである
///
/// **初期スタックは 1 ページしかマップしていない**（`crate::userland` の
/// `build_initial_stack`）。表と文字列はその中に収める。**その判定は既にあり、
/// 入らなければ `checked_sub` が `None` を返して `ArgumentsTooLong` になる。**
///
/// **ここはカーネル側の緩衝の大きさである。** ページより先に効くので、
/// **実際に返るのは `-E2BIG` のほうである。** 1024 を採るのは、
/// **いま渡している `argv` が 19 バイト**（`syscall-test` の `"syscall-test"` と
/// `"alpha"`、NUL 込み）で、**その 50 倍を超える余裕**だからである。
///
/// # スタックへ置く
///
/// **`spawn_from_ring3` のローカルである。** 1024 バイトは
/// `deferred-decisions.md` の「大きなスタック配列とガード幅」が示す 4096 バイトを
/// 越えない。**越えるなら `static` へ移す**（`MAX_EXECUTABLE_SIZE` と同じ形）。
pub const MAX_ARGV_BYTES: usize = 1024;

/// [`SYS_SPAWN`] が受け取る `envp` の総バイト数の上限（NUL を含む。f-2。`ADR-0053`）。
///
/// # `MAX_ARGV_BYTES` と同じ 1024 にしてある
///
/// **上限が別の理由で決まっているので、定数も別に持つ**——`argv` は語の数と
/// 長さ、`envp` は環境の本数（[`crate::userland::MAX_ENVP`] = 8）と 1 行の長さ
/// （[`crate::userland::ENV_LINE_MAX`] = 128）である。**8 × 128 = 1024 で、
/// 表が満杯でも収まる。**
///
/// # ページの判定は最後に在る
///
/// **初期スタックは 1 ページである**（`crate::userland` の `build_initial_stack`）。
/// **最悪で `argv` と `envp` の文字列が 2KiB、表が 144 バイトで、1 ページに収まる。**
/// **残りはプログラム自身のスタックなので、`user-stack` の `over_half` を見ること**
/// （`ADR-0041` の Decision 4）。
pub const MAX_ENVP_BYTES: usize = 1024;

/// probe が返す既知の戻り値。ユーザーはこれを RAX で受け取り、ユーザースタックへ
/// store する。カーネルが例外による終了処理の後に読み戻して一致を確かめることで、戻り値が RAX 経由で
/// Ring 3 へ渡ったことを実証する。`-errno` の範囲（`-1..-4095`）と紛れない値にする。
pub const PROBE_RETURN: u64 = 0x00C0_FFEE;

/// probe の呼び出しでユーザーが各引数レジスタ（RDI/RSI/RDX/R10/R8/R9）へ入れる
/// 既知値。**レジスタごとに区別できる値**にする（第 4 引数を R10 でなく RCX から
/// 読む破壊テストが、記録した第 4 引数の食い違いとして必ず現れるように）。
pub const PROBE_ARGS: [u64; 6] = [
    0x1111_1111,
    0x2222_2222,
    0x3333_3333,
    0x4444_4444,
    0x5555_5555,
    0x6666_6666,
];

/// 遠征の 1 本が持つ、システムコール側の状態（W1-a。W1-c-3 で記録も加えた）。
///
/// # 記録は W1-c-3 でここへ移した
///
/// **W1-a では正しさの 4 つだけを置き、`WRITE_*` / `LAST_*` / `INVOCATION_COUNT` などの
/// 記録は大域に残した**——**動かすと「緑のまま、主張している中身が変わる」形になるからである。**
/// **W1-c-3 で、[`Records`] の欄（`PROBE_*` を除く 10 欄）をここへ移した**
/// ——**2 本目が最初のシステムコールで 5 個、`write` で 3 個を触る**
/// （`docs/wayland-inventory.md` の「W1-c の 2 本目は、17 個のうち何個を触るか」）。
/// **W1-c-3 の時点ではスロットが必ず 0 だったので、中身は変わらなかった。** **W1-c-4 の
/// `concurrent-test` で、足した 1 本がスロット 1 の欄を使う。**
///
/// **`PROBE_*` は移していない。** **起動時の probe しか使わない。**
struct SyscallState {
    /// 今 Ring 3 が使っているウィンドウの下端と上端（S9-b-3-2b）。
    ///
    /// # 据えるのは Ring 3 へ落ちる側である
    ///
    /// [`crate::arch::x86_64::run_excursion`] が遠征の間だけ据え、戻るときに元へ戻す。**据えないまま
    /// ここへ来ることはない**——[`validate_user_range`] を呼ぶのは [`dispatch`] だけで、
    /// あちらは `syscall_entry` からしか来ず、`syscall_entry` は Ring 3 からしか来ない。
    ///
    /// # 既定値は空のウィンドウである
    ///
    /// `(0, 0)` は**どんな長さ 1 以上の範囲も受理しない。** 据え忘れたときに黙って
    /// 通る形にしない。**安全側は「ウィンドウが無ければ何も通さない」である。**
    user_window_start: AtomicU64,
    user_window_end: AtomicU64,
    /// [`SYS_EXIT`] を受け取ったか（S9-b-3-1）。**呼び出し側は、遠征から戻った理由が
    /// 終了なのか例外による終了処理なのかをこれで区別する。**
    process_exited: AtomicBool,
    /// 印を立てた側（M3a の 3-1b。2026-10-14）。池のスレッドのタスクなら池の添字、主スレッドなら [`NO_THREAD`]。
    /// **印を立てたスレッドだけが、同じスロットの待っているタスクを起こす**（[`end_thread_after_process_exit`]）——眠っている
    /// 間に別のスレッドが印を立てた側と、入口の前後の値では見分けられない（眠る `futex` は、入口では印が無く、戻りでは在る）。
    process_end_setter: AtomicUsize,
    /// [`SYS_EXIT`] が受け取った終了状態（RDI）。[`SyscallState::process_exited`] が真のときだけ意味を持つ。
    process_exit_status: AtomicU64,
    /// `futex` の `FUTEX_WAIT` で、値が同じで待つ場面になったアドレス（2026-10-06）。**起こすスレッドが居ないので、
    /// プロセスを終わらせる**。0 なら起きていない。載せる側が、判定の行に出す。
    futex_deadlock_address: AtomicU64,
    /// `syscall_entry` が呼ばれた回数（会計用。W1-c-3 で大域から移した）。
    invocation_count: AtomicU64,
    /// 知らない番号（`-ENOSYS` を返した）の回数と、その最後の番号（2026-10-06）。
    unknown_numbers: AtomicU64,
    last_unknown_number: AtomicU64,
    /// `tkill` で自分へ送って、終わらせることになったシグナルの番号（2026-10-06。無ければ 0）。
    signal_that_ended_the_process: AtomicU64,
    /// 直近に受け取った番号（RAX）。往復検証で PROBE_NUMBER と突き合わせる。
    last_number: AtomicU64,
    /// 直近に受け取った 6 引数（RDI/RSI/RDX/R10/R8/R9）。PROBE_ARGS と突き合わせる。
    last_args: [AtomicU64; 6],
    /// `syscall_entry` が走ったときの RSP（RSP0 スタックのはず）。読み戻し検証に使う。**主スレッドの入口だけが書く**
    /// （池のスレッドのタスクの入口は書かない。M3a の 3-1b）。
    handler_sp: AtomicU64,
    /// 入場時点の [`crate::arch::x86_64::ring3`] の「今 Ring 3 にいる」の値（S8-b）。**Ring 3 から
    /// 来たのなら真のはず**で、往復検証が突き合わせる。
    in_ring3_at_entry: AtomicBool,
    /// [`SYS_WRITE`] が最後に受け取った fd。
    write_fd: AtomicU64,
    /// [`SYS_WRITE`] が最後に記録したバイト数。
    write_len: AtomicU64,
    /// [`SYS_WRITE`] が最後に記録したバイト列。
    write_buf: [AtomicU8; WRITE_BUF_LEN],
}

impl SyscallState {
    const fn new() -> Self {
        Self {
            user_window_start: AtomicU64::new(0),
            user_window_end: AtomicU64::new(0),
            process_exited: AtomicBool::new(false),
            process_end_setter: AtomicUsize::new(NO_THREAD),
            process_exit_status: AtomicU64::new(0),
            futex_deadlock_address: AtomicU64::new(0),
            invocation_count: AtomicU64::new(0),
            unknown_numbers: AtomicU64::new(0),
            last_unknown_number: AtomicU64::new(0),
            signal_that_ended_the_process: AtomicU64::new(0),
            last_number: AtomicU64::new(0),
            last_args: [const { AtomicU64::new(0) }; 6],
            handler_sp: AtomicU64::new(0),
            in_ring3_at_entry: AtomicBool::new(false),
            write_fd: AtomicU64::new(0),
            write_len: AtomicU64::new(0),
            write_buf: [const { AtomicU8::new(0) }; WRITE_BUF_LEN],
        }
    }
}

/// システムコール側の状態、スロットごと（W1-a）。
static SYSCALL_STATE: [SyscallState; crate::arch::x86_64::USER_TASK_SLOTS] =
    [const { SyscallState::new() }; crate::arch::x86_64::USER_TASK_SLOTS];

/// 今のタスクのシステムコール側の状態を引く（W1-a。W1-c-3 でタスクのスロットから引く形にした）。
///
/// **既定の起動では必ずスロット 0 である**（`crate::arch::x86_64::current_excursion_slot`。**W1-c-4 の
/// `concurrent-test` では足した 1 本がスロット 1 を引く**）。
#[inline(always)]
fn state() -> &'static SyscallState {
    &SYSCALL_STATE[crate::arch::x86_64::current_excursion_slot()]
}

/// [`PROBE_NUMBER`] を受け取ったか（S9-b-3-2a）。
static PROBE_INVOKED: AtomicBool = AtomicBool::new(false);
/// [`PROBE_NUMBER`] の呼び出しで届いた 6 引数（S9-b-3-2a）。
///
/// # なぜ `SyscallState::last_args` で足りないか
///
/// あちらは**直近の呼び出し**を持つ。**起動時の battery は 1 回しか発行しないので
/// 足りていた**が、ユーザープログラムは 4 回発行する（probe・`write`・未実装の
/// 番号・`exit`）。**最後の `exit` で上書きされ、probe の引数は残らない。**
///
/// **番号ごとに要るのではなく、「主張したい 1 回」が要る。** 主張は
/// 「6 引数が `ADR-0020` の規約どおりに届くこと」で、それを言えるのは probe の
/// 回だけである。
static PROBE_SEEN_ARGS: [AtomicU64; 6] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

// **`INVOCATION_COUNT` / `LAST_NUMBER` / `LAST_ARGS` / `HANDLER_RSP` /
// `IN_RING3_AT_ENTRY` は W1-c-3 で [`SyscallState`] へ移した。**

/// 検証済みのユーザー範囲を表す証明トークン（M5-f-2-2、案T）。
///
/// **フィールドは private で、公開コンストラクタを持たない。** 構築できるのは同一
/// モジュール内の [`validate_user_range`] だけである。したがって [`copy_from_user`] が
/// `&UserSlice` を要求することで、**モジュール外の全呼び出し元に対しては「検証を経ないと
/// ユーザーメモリを読めない」ことが型で保証される。**
///
/// # 型で保証される範囲と、規律で守る範囲
///
/// この保証はモジュール境界に依存する。同一 `syscall.rs` モジュール内からは private
/// フィールドに触れるため `UserSlice { .. }` を直接構築できてしまう。したがって:
/// - モジュール外: 検証を経ないと `UserSlice` が作れない（型で保証）。
/// - モジュール内: 直接構築は `copy-skip-validate` 破壊テストの feature 専用であり、通常コードでは
///   行わない（この規律は型ではなくレビューで守る）。`copy-skip-validate` はまさにこの境界を
///   突く破壊テストである。
///
/// # 有効期間
///
/// `UserSlice` は**同一 syscall 内・同一アドレス空間でのみ有効**。跨いで保持しない
/// （static 等に置かない）。higher-half B 後のプロセス別アドレス空間では、トークンは
/// 「その CR3 の下でのみ有効」になるため、CR3 を跨いで使わない制約を f-3 で型（世代/CR3 を
/// 持たせる等）または doc で担保する（再確認の申し送り。verification-coverage 参照）。
pub struct UserSlice {
    buf: u64,
    len: u64,
}

impl UserSlice {
    /// 範囲の先頭アドレス（ユーザー VA）。
    pub fn buf(&self) -> u64 {
        self.buf
    }
    /// 範囲の長さ（バイト）。
    pub fn len(&self) -> u64 {
        self.len
    }
    /// 範囲が空（len==0）か。len==0 は常に受理されるので有効なトークンとして存在しうる。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// 書き込み可まで確かめたユーザー範囲を表す証明トークン（2026-10-01）。
///
/// **[`UserSlice`] と同じ形で、作れるのは [`validate_user_range_for_write`] だけである。**
/// [`copy_to_user`] がこの型を求めるので、**書き込み可を確かめていない範囲へは書けない**
/// （読むための [`UserSlice`] を渡すとコンパイルが通らない）。
///
/// **読むためのトークンとしても使える**（[`UserSliceMut::as_readable`]）——読んでから書き戻す
/// 入口（`poll` の `pollfd` の並び）のためである。書けるユーザーの範囲は読める。
///
/// 有効期間は [`UserSlice`] と同じである（同じシステムコールの中、同じアドレス空間）。
pub struct UserSliceMut {
    slice: UserSlice,
}

impl UserSliceMut {
    /// 範囲の先頭アドレス（ユーザー VA）。
    pub fn buf(&self) -> u64 {
        self.slice.buf
    }
    /// 範囲の長さ（バイト）。
    pub fn len(&self) -> u64 {
        self.slice.len
    }
    /// 範囲が空（len==0）か。
    pub fn is_empty(&self) -> bool {
        self.slice.len == 0
    }
    /// 読むためのトークンとして見る。
    pub fn as_readable(&self) -> &UserSlice {
        &self.slice
    }
}

/// 指定した [buf, buf+len) が Ring 3 からアクセス可能かを、**カーネルが読みに
/// 踏み込む前に**判定し、可なら証明トークン [`UserSlice`] を返す（M5-f-2-1 / M5-f-2-2）。
/// **カーネルが書く範囲は [`validate_user_range_for_write`] で確かめる**（2026-10-01）。
///
/// **len==0 は常に受理する。** 0 バイトのアクセスは buf を問わず安全であり、この
/// 契約はこの検証器を共有する全 syscall が継承する（呼び出し側で短絡しない）。
/// それ以外は次を満たすとき `Some`:
///   (a) 長さの加算にオーバーフローが無い（`checked_add`）。
///   (b) 範囲が**今 Ring 3 が使っているウィンドウ**に収まる（[`user_window`]）。
///   (c) 範囲を跨ぐ全 4KiB ページが present && 全階層 U=1
///       （[`crate::arch::x86_64::walk_page_table_user_accessible`]）。
///       **書くための確かめは、全階層で書き込み可であることも求める。**
///
/// (a)(b)(c-present) は多層防御として (c-U=1) に冗長で、単独では隔離した破壊テストでの確認が
/// できない（詳細は verification-coverage）。それらは default battery の first-line
/// 拒否者として実運用・実証される。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が walk_page_table_user_accessible の契約を満たすこと。
pub unsafe fn validate_user_range(
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    buf: u64,
    len: u64,
) -> Option<UserSlice> {
    // SAFETY: 呼び出し元契約による。
    unsafe {
        validated_range(
            page_table_root,
            direct_map,
            buf,
            len,
            crate::arch::x86_64::UserAccess::Read,
        )
    }
}

/// 指定した [buf, buf+len) へ**カーネルが書いてよいか**を、書く前に判定し、可なら証明トークン
/// [`UserSliceMut`] を返す（2026-10-01）。
///
/// [`validate_user_range`] の条件に加えて、**範囲を跨ぐ全ページが全階層で書き込み可であること**を求める。
/// **読み取り専用のユーザーページ（プログラムの `.text` や `.rodata`）を書き込み先に渡されたら、
/// 書かずに断る**（呼ぶ側は `-EFAULT` を返す）。確かめずに書くと、`CR0.WP` が立っているので Ring 0 の
/// #PF になり、カーネルが止まる（直す前の形で実測した）。len==0 は、読む側と同じく常に受理する。
///
/// # 確かめた後、書くまでの間
///
/// **確かめてから書くまでの間に BKL を解いてはいけない。** プロセスはスレッドを持つ（M3a）ので、ある流れが BKL を解いて
/// 待っている間に、同じプロセスの別のスレッドが `munmap`・`mprotect`・`brk` でこの範囲のマッピングを変えられる。マッピングを
/// 変える入口も BKL を持って走るので、BKL を持ったまま確かめて書く間は変わらない。
///
/// **待つ入口は、起きた後、書く直前に確かめ直す**（パイプ・ソケット・端末・入力の `read`、`poll` の `revents` の書き戻し、
/// eventfd・timerfd の `read`。2026-10-22。`ADR-0063` の Addendum）。待つ前に確かめた結果を、起きた後の書きに使わない。
/// 待つ間に握っておく値（`readv`・`writev` の iovec のコピーなど）も、別のスレッドが上書きできる場所に置かない
/// （`IOV_COPIES` は流れごと。2026-10-23）。空間の破棄はプロセスの終わりにしか起きない。
///
/// # Safety
///
/// [`validate_user_range`] と同じ契約。
pub unsafe fn validate_user_range_for_write(
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    buf: u64,
    len: u64,
) -> Option<UserSliceMut> {
    // SAFETY: 呼び出し元契約による。
    unsafe {
        validated_range(
            page_table_root,
            direct_map,
            buf,
            len,
            crate::arch::x86_64::UserAccess::Write,
        )
    }
    .map(|slice| UserSliceMut { slice })
}

/// [`validate_user_range`] と [`validate_user_range_for_write`] の本体。**違いは `access` だけである。**
///
/// # Safety
///
/// [`validate_user_range`] と同じ契約。
unsafe fn validated_range(
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    buf: u64,
    len: u64,
    access: crate::arch::x86_64::UserAccess,
) -> Option<UserSlice> {
    // 破壊テスト (M5-f-2-1, skip-all): 検証器を常に受理にする。検証器の全体機能停止を
    // battery が検出して halt する（多層防御の最後の砦の確認）。
    #[cfg(feature = "syscall-test-validate-skip-all")]
    {
        let _ = (page_table_root, direct_map, access);
        return Some(UserSlice { buf, len });
    }
    #[cfg(not(feature = "syscall-test-validate-skip-all"))]
    {
        // (a) len==0 は常に受理（契約）。
        if len == 0 {
            return Some(UserSlice { buf, len });
        }
        // (a) 加算オーバーフロー無し。end は排他的上端（buf+len）。
        let end = buf.checked_add(len)?;
        // (b) 範囲が**今のウィンドウ**に収まっていること（S9-b-3-2b で 1 つにまとめた）。
        // **またぐ範囲が受理されないのは、ウィンドウが 1 つしかないからである**（S9-b-1 から
        // S9-b-3-2a まではウィンドウが 2 つあり、「またいだものは受理しない」と書いて
        // いた。いまは書く条件ではなく構造の帰結である）。
        let (window_start, window_end) = user_window();
        if buf < window_start || end > window_end {
            return None;
        }
        // (c) 範囲を跨ぐ全 4KiB ページを walk。境界非整列でも先頭・末尾を覆う。
        let first_page = buf & !0xFFF;
        let full_last_page = (end - 1) & !0xFFF;
        // 破壊テスト (M5-f-2-1, skip-laststep): 走査上端を先頭ページに潰し、先頭ページだけを
        // 検証する。無効4（跨ぎ）の末尾無効を取り逃し、battery が検出して halt する。
        let last_page = if cfg!(feature = "syscall-test-validate-skip-laststep") {
            first_page
        } else {
            full_last_page
        };
        let mut page = first_page;
        while page <= last_page {
            let virt = common::addr::VirtAddr::new(page)?;
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。読み取りのみ。
            if unsafe {
                crate::arch::x86_64::walk_page_table_user_accessible(
                    page_table_root,
                    direct_map,
                    virt,
                    access,
                )
            }
            .is_err()
            {
                return None;
            }
            page += 0x1000;
        }
        Some(UserSlice { buf, len })
    }
}

/// [`validate_user_range`] の bool 版（M5-f-2-1 の SYS_CHECK_PTR 用）。可なら true。
///
/// # Safety
///
/// [`validate_user_range`] と同じ契約。
pub unsafe fn user_range_accessible(
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    buf: u64,
    len: u64,
) -> bool {
    // SAFETY: 呼び出し元契約による。
    unsafe { validate_user_range(page_table_root, direct_map, buf, len) }.is_some()
}

/// 検証済みの [`UserSlice`] から `dst` へ、範囲内バイトだけを読む bounded read
/// （M5-f-2-2）。**`UserSlice` を要求するので、検証を経ないと呼べない。**
///
/// ユーザーバイトは稼働中アドレス空間の VA を直接参照する（present・U=1 でマップ済み、
/// SMAP 未有効なのでカーネルが直接読める。テーブル walk は検証で使うが、データ読みに
/// direct_map は要らない）。読んだバイト数を返す。
///
/// **TOCTOU について。** 検証と読みが実質アトミックなのは、syscall_entry が IF=0 で入りプリエンプトが来ないこと
/// （`int 0x80` は割り込みゲートが、`syscall` 命令は SFMASK が IF を落とす。`crate::arch::x86_64::system_call_entry`）と、
/// **検証から読みまで BKL を保持したままユーザーメモリへ触ること**（`spawn` は途中で BKL を解くが、パスと `argv` を
/// コピーする区間は解く前に置いてある）、の構造条件に依存する。同じプロセスの別のスレッドもマッピングを変えられるが
/// （`munmap`・`mprotect`・`brk`）、それも BKL を持って走るので、BKL を持ち続ける間は変わらない。**BKL を解いて待つ入口は、
/// 起きた後に検証し直してから読む**（[`validate_user_range_for_write`] の「確かめた後、書くまでの間」と同じ決まり）。
///
/// # Safety
///
/// `slice` が現在のアドレス空間に対して有効に検証されていること（[`validate_user_range`]
/// が返したものであること）。`dst` が読むバイト数を収められること。
pub unsafe fn copy_from_user(dst: &mut [u8], slice: &UserSlice) -> usize {
    // 破壊テスト (M5-f-2-2, copy-overrun): len を 1 バイト超えて読む。末尾の有効ページ内に置いた
    // 余分な既知バイトが総和へ混ざり、内容往復のチェックサムが決定的に食い違う（#PF は副次）。
    let n = slice.len as usize
        + if cfg!(feature = "syscall-test-copy-overrun") {
            1
        } else {
            0
        };
    // dst に収まる分だけ読む（copy-overrun で n が dst を超えても範囲外にしない）。
    let count = n.min(dst.len());
    for (i, slot) in dst.iter_mut().enumerate().take(count) {
        // SAFETY: slice は検証済みで、buf+i は present・U=1 のユーザーページ。SMAP 未有効。
        *slot = unsafe { core::ptr::read_volatile((slice.buf as *const u8).add(i)) };
    }
    count
}

/// 検証済みの範囲の `at` バイト目から、カーネルのバイト列を書く（S10-b）。
///
/// 書いた長さを返す。**トークンの長さを越えて書かない**ので、
/// `at + src.len()` が [`UserSlice::len`] を越える場合は、越えない分だけ書く。
///
/// # なぜ `at` を取るか
///
/// **`read` は 1 回の呼び出しで複数のブロックからコピーする。** ブロックごとに
/// トークンを作り直すと、**作り直すたびに検証を通さなければ意味が無い**
/// （通さずに作れば `UserSlice` の保証が崩れる）。**1 つのトークンの中を
/// 進む形にすれば、検証は 1 回で足りる。**
///
/// # Safety
///
/// `slice` が [`validate_user_range_for_write`] を通った検証済みトークンであること
/// （**書き込み可まで確かめてある**。型がそれを求める）。**確かめた後に、その範囲のマッピングが
/// 変わっていないこと**（[`validate_user_range_for_write`] の「確かめた後、書くまでの間」）。
pub unsafe fn copy_to_user(slice: &UserSliceMut, at: u64, src: &[u8]) -> usize {
    let Some(room) = slice.len().checked_sub(at) else {
        return 0;
    };
    let count = src.len().min(room as usize);
    for (i, byte) in src.iter().enumerate().take(count) {
        // SAFETY: slice は書き込み可まで検証済みで、buf+at+i は present・U=1・W=1 のユーザーページ。
        // count が room を越えないので、トークンの範囲を出ない。SMAP 未有効。
        unsafe {
            core::ptr::write_volatile(
                (slice.buf() as *mut u8).add((at + i as u64) as usize),
                *byte,
            )
        };
    }
    count
}

/// 番号を実装へ振り分ける（M5-f-1-2 / M5-f-2-1）。
///
/// probe は既知の戻り値 [`PROBE_RETURN`] を返す。SYS_CHECK_PTR はユーザーポインタの
/// 範囲を検証し、可なら 0、不可なら -EFAULT を返す（**バイトは読まない**。copy は M5-f-2-2）。
/// SYS_CHECKSUM は範囲を検証してから範囲内バイトを読み総和を返す。不正な範囲なら -EFAULT、長さが
/// [`CHECKSUM_BUF_LEN`] を超えるなら -EINVAL。知らない番号は `-ENOSYS`。
///
/// **[`SYS_EXIT`] だけは記録して終わる**（S9-b-3-1）。**戻り値では「戻らない」を
/// 表せない**ので、Ring 3 へ返さない分岐は [`syscall_entry`] が持つ（あちらの
/// 「exit は出口を通らない」の節）。
///`page_table_root` / `direct_map` は稼働中テーブルのもの（syscall_entry
/// が用意する）で、ポインタ検証にのみ使う。
///
/// # `exit_group`（231）は `exit` と同じ
///
/// あちらは「呼んだスレッドが属するスレッドグループ全体を終わらせる」呼び出しで、
/// **ZeikOS にはスレッドの概念が無い。** 以前は「`exit` と区別できる振る舞いが書けないので、スレッドを作る段階で
/// 足す」としていた。**この前提は 2026-10-04 に変わった**（`ADR-0074`。Linux のプログラムをそのまま動かすことを
/// 目指す）。Linux 向けの libc は、スレッドを使わないプログラムでも、終わるときに `exit_group` を呼ぶ。
/// **2026-10-06 に足した。** スレッドが無い間は `exit` と同じ振る舞いである（同じ分岐を通る）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`user_range_accessible`] の契約を満たすこと。
unsafe fn dispatch(
    number: u64,
    args: &[u64; 6],
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // 破壊テスト (2026-10-06, excursion-overflow-depth0-test / -depth1-test / excursion-budget-test): 遠征スタックを
    // あふれさせるか、止まる線を越える深さまで使う。中身は `ring3` の側に在る。
    #[cfg(any(
        feature = "excursion-overflow-depth0-test",
        feature = "excursion-overflow-depth1-test",
        feature = "excursion-budget-test"
    ))]
    crate::arch::x86_64::excursion_stack_sabotage_at_system_call(number == SYS_WRITE);
    match number {
        PROBE_NUMBER => {
            // **この回の引数を残す（S9-b-3-2a）。** `SyscallState::last_args` は後続の呼び出しで
            // 上書きされるので、**主張したい 1 回**をここで押さえる。
            for (slot, value) in PROBE_SEEN_ARGS.iter().zip(args.iter()) {
                slot.store(*value, Ordering::SeqCst);
            }
            PROBE_INVOKED.store(true, Ordering::SeqCst);
            PROBE_RETURN
        }
        SYS_CHECK_PTR => {
            let buf = args[0];
            let len = args[1];
            // **踏み込む前に**範囲を検証する。可なら 0、不可なら -EFAULT。この段階は
            // バイトを読まない（copy は M5-f-2-2）。
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            if unsafe { user_range_accessible(page_table_root, direct_map, buf, len) } {
                0
            } else {
                (-EFAULT) as u64
            }
        }
        SYS_WRITE => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_write(args[0], args[1], args[2], page_table_root, direct_map, bkl) }
        }
        SYS_CHECKSUM => {
            let buf = args[0];
            let len = args[1];
            // 長さがカーネルバッファを超える。**アドレスの問題ではないので
            // -EINVAL であって -EFAULT ではない**（S9-a で分けた）。
            //
            // 破壊テスト (S9-a, einval-as-efault): 分ける前の -EFAULT へ戻す。長さの誤りと
            // アドレスの誤りが同じ errno へ潰れ、over-long の判定行が検出する。
            if len as usize > CHECKSUM_BUF_LEN {
                #[cfg(not(feature = "syscall-test-einval-as-efault"))]
                let errno = EINVAL;
                #[cfg(feature = "syscall-test-einval-as-efault")]
                let errno = EFAULT;
                return (-errno) as u64;
            }
            // **踏み込む前に検証する。** 検証済みトークン UserSlice を得てから読む。
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            #[cfg(not(feature = "syscall-test-copy-skip-validate"))]
            let slice = unsafe { validate_user_range(page_table_root, direct_map, buf, len) };
            // 破壊テスト (M5-f-2-2, copy-skip-validate): 検証を経ずに UserSlice をモジュール内で
            // 直接構築する（型保証の境界を突く。モジュール内なので private フィールドに触れる）。
            // カーネルポインタを渡すと、-EFAULT のはずが総和が返り verify が検出して halt する。
            #[cfg(feature = "syscall-test-copy-skip-validate")]
            let slice = Some(UserSlice { buf, len });
            let Some(slice) = slice else {
                return (-EFAULT) as u64;
            };
            let mut kbuf = [0u8; CHECKSUM_BUF_LEN];
            // SAFETY: slice は検証済み（copy-skip-validate を除く）。dst は len+破壊1 を収める。
            let read = unsafe { copy_from_user(&mut kbuf, &slice) };
            kbuf[..read].iter().map(|b| *b as u64).sum()
        }
        SYS_SPAWN => {
            // **ここへは来ない。** [`SYS_SPAWN`] は [`syscall_entry`] が持つ——
            // **BKL を解いてから入る必要があり、ガードはあちらのローカルである**
            // （[`SYS_EXIT`] が「戻らない」を表せないのであちらに在るのと同じ形）。
            //
            // **受け皿として置く。** 落とすと `-ENOSYS` へ落ち、
            // **「実装していない」と「入口を間違えた」が同じ返り値になる。**
            (-EAGAIN) as u64
        }
        SYS_READ => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe {
                sys_read(
                    args[0],
                    args[1],
                    args[2],
                    Waiting::Allowed,
                    page_table_root,
                    direct_map,
                    bkl,
                )
            }
        }
        SYS_READV | SYS_WRITEV => {
            // SAFETY: 同上。
            unsafe {
                vectored_from_ring3(
                    number == SYS_WRITEV,
                    args[0],
                    args[1],
                    args[2],
                    page_table_root,
                    direct_map,
                    bkl,
                )
            }
        }
        // **`madvise` は助言で、どれも受けて何もしない**（2026-10-06。musl の `malloc` が返す前に `MADV_DONTNEED` を打つ
        // ことが在る。ページの境界に無いアドレスは Linux と同じく `-EINVAL`）。
        SYS_MADVISE => {
            if args[0].is_multiple_of(crate::mappings::PAGE_SIZE) {
                0
            } else {
                (-EINVAL) as u64
            }
        }
        // **プロセスの番号は決まった値である**（2026-10-06。`ADR-0085` の決定 8——`getpid` はどのプロセスでも 1）。
        SYS_GETPID => THE_ONLY_TID,
        // **スレッドの番号は、池のタスクなら自分の tid、主スレッドなら 1**（M3a。2026-10-14。`ADR-0085` の決定 8）。
        SYS_GETTID => crate::task::current_tid(),
        SYS_CLONE => {
            // **ここへは来ない。** [`SYS_CLONE`] は [`syscall_entry`] が持つ——親の文脈（`IrqContext`）をコピーするので、
            // `dispatch` の引数では足りない（[`SYS_SPAWN`] と同じ形の受け皿）。
            (-EAGAIN) as u64
        }
        SYS_TKILL => sys_tkill(args[0], args[1]),
        SYS_GETDENTS64 => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_getdents64(args[0], args[1], args[2], page_table_root, direct_map) }
        }
        SYS_STAT => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_stat(args[0], args[1], page_table_root, direct_map) }
        }
        SYS_OPEN => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_open(args[0], args[1], page_table_root, direct_map) }
        }
        // **`FIONBIO` は fd の種類によらない**（2026-10-19。Linux も種類を問わず `O_NONBLOCK` を変える）。画面と端末の
        // 振り分けより前に分ける。
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        SYS_IOCTL if args[1] == FIONBIO => unsafe {
            fionbio_from_ring3(args[0], args[2], page_table_root, direct_map)
        },
        SYS_IOCTL => {
            // **画面の fd は別の関数（`ADR-0066` の Y-c）。** **`present` は BKL を解いてコピーする**ので、
            // ガードを渡せる関数へ分ける。**`#[inline(never)]` で、コピーは `dispatch` の枠に乗らない。**
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            match unsafe {
                screen_ioctl_from_ring3(args[0], args[1], args[2], page_table_root, direct_map, bkl)
            } {
                Some(result) => result,
                // SAFETY: 同上。
                None => unsafe {
                    sys_ioctl(args[0], args[1], args[2], page_table_root, direct_map)
                },
            }
        }
        SYS_BRK => {
            // SAFETY: 呼び出し元契約により direct_map は有効で、
            // 遠征の中なので CR3 はこのプロセスのものである。
            unsafe { sys_brk(args[0], direct_map, bkl) }
        }
        SYS_LSEEK => sys_lseek(args[0], args[1], args[2]),
        SYS_ARCH_PRCTL => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_arch_prctl(args[0], args[1], page_table_root, direct_map) }
        }
        SYS_CLOCK_GETTIME => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_clock_gettime(args[0], args[1], page_table_root, direct_map) }
        }
        SYS_CLOCK_SETTIME => sys_clock_settime(args[0]),
        SYS_CLOCK_NANOSLEEP => {
            // SAFETY: 同上。
            unsafe {
                sys_clock_nanosleep(args[0], args[1], args[2], page_table_root, direct_map, bkl)
            }
        }
        // **`sched_yield` は、BKL を解いて 1 度譲る**（M3a。2026-10-14。`m3a-rust` が `join` の前に打つ。musl の
        // `pthread_create` の後に、スレッドへ CPU を渡す道）。待つ理由は無いので `Ready` のままで、輪の次のタスク
        // （足した 1 本・池・主スレッド）が選ばれる。
        SYS_SCHED_YIELD => {
            drop(bkl.take());
            crate::task::yield_now();
            *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
            0
        }
        SYS_NANOSLEEP => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_nanosleep(args[0], page_table_root, direct_map, bkl) }
        }
        SYS_MKDIR => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_directory(args[0], DirectoryOp::Create, page_table_root, direct_map) }
        }
        SYS_RMDIR => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_directory(args[0], DirectoryOp::Remove, page_table_root, direct_map) }
        }
        SYS_UNLINK => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_unlink(args[0], page_table_root, direct_map) }
        }
        // **unix ドメインのストリームソケット（`ADR-0064`）。** **5 つとも本体は
        // `#[inline(never)]` の関数である**——**この `match` の枠に局所を乗せない。**
        // **`spawn` の経路には載っていないので、`syscall-test` の高水位は動かない見込みである。**
        SYS_OPEN_INPUT => open_input_from_ring3(),
        SYS_OPEN_SCREEN => open_screen_from_ring3(ScreenOpenedBy::PrivateNumber),
        #[cfg(feature = "linux-socket-test")]
        SYS_SLEEPS_READING => sleeps_reading_from_ring3(args[0]),
        // **多重待ち（`ADR-0066` の Y-b）。** **`#[inline(never)]` で、コピーは `dispatch` の
        // 枠に乗らない。**
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        SYS_POLL => unsafe {
            poll_from_ring3(args[0], args[1], args[2], page_table_root, direct_map, bkl)
        },
        // SAFETY: 同上。`bkl` はいま保持しているガードである。
        SYS_PPOLL => unsafe { ppoll_from_ring3(args, page_table_root, direct_map, bkl) },
        SYS_SOCKET => socket_from_ring3(args[0], args[1], args[2]),
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        SYS_BIND => unsafe {
            bind_from_ring3(args[0], args[1], args[2], page_table_root, direct_map)
        },
        SYS_LISTEN => listen_from_ring3(args[0], args[1]),
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。`bkl` はいま保持しているガードである。
        SYS_ACCEPT => unsafe {
            accept_from_ring3(
                args[0],
                args[1],
                args[2],
                0,
                page_table_root,
                direct_map,
                bkl,
            )
        },
        // **`accept4` は `SOCK_CLOEXEC` を fd の印に持ち（2026-10-20）、`SOCK_NONBLOCK` で受けた fd に待たない印を立てる**（`ADR-0087`。
        // Rust の std が打つ。印は 2026-10-19 から）。
        // SAFETY: 同上。
        SYS_ACCEPT4 => unsafe {
            accept_from_ring3(
                args[0],
                args[1],
                args[2],
                args[3],
                page_table_root,
                direct_map,
                bkl,
            )
        },
        // SAFETY: 同上。
        SYS_CONNECT => unsafe {
            connect_from_ring3(args[0], args[1], args[2], page_table_root, direct_map)
        },
        // **共有メモリと fd の受け渡し（`ADR-0065`）。** **5 つとも `#[inline(never)]` で、
        // `spawn` の経路には載っていない**——**`mmap` は `brk` と同じ `map_4kib` を使う。**
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        SYS_MEMFD_CREATE => unsafe {
            memfd_create_from_ring3(args[0], args[1], page_table_root, direct_map, bkl)
        },
        SYS_FTRUNCATE => ftruncate_from_ring3(args[0], args[1], bkl),
        SYS_FLOCK => sys_flock(args[0], args[1], bkl),
        // **eventfd**（2026-10-19）。`eventfd` は `flags` の無い古い形である。
        SYS_EVENTFD2 => eventfd_from_ring3(args[0], args[1]),
        SYS_EVENTFD => eventfd_from_ring3(args[0], 0),
        // **timerfd**（2026-10-19）。
        SYS_TIMERFD_CREATE => timerfd_create_from_ring3(args[0], args[1]),
        // **epoll**（2026-10-19。`ADR-0088`）。`epoll_create` は `size` だけの古い形、`epoll_wait` は `sigmask` の無い形である。
        SYS_EPOLL_CREATE1 => epoll_create_from_ring3(args[0]),
        SYS_EPOLL_CREATE => {
            if (args[0] as i32) <= 0 {
                (-EINVAL) as u64
            } else {
                epoll_create_from_ring3(0)
            }
        }
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        SYS_EPOLL_CTL => unsafe { epoll_ctl_from_ring3(args, page_table_root, direct_map) },
        // SAFETY: 同上。`bkl` はいま保持しているガードである。
        SYS_EPOLL_PWAIT => unsafe {
            epoll_wait_from_ring3(args, true, page_table_root, direct_map, bkl)
        },
        // SAFETY: 同上。
        SYS_EPOLL_WAIT => unsafe {
            epoll_wait_from_ring3(args, false, page_table_root, direct_map, bkl)
        },
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        SYS_TIMERFD_SETTIME => unsafe {
            timerfd_settime_from_ring3(args, page_table_root, direct_map)
        },
        // SAFETY: 同上。
        SYS_TIMERFD_GETTIME => unsafe {
            timerfd_gettime_from_ring3(args[0], args[1], page_table_root, direct_map)
        },
        // SAFETY: 呼び出し元契約により direct_map は有効で、遠征の中なので CR3 はこのプロセスのもの。
        SYS_MMAP => unsafe { mmap_from_ring3(args, direct_map, bkl) },
        // SAFETY: 同上。
        SYS_MUNMAP => unsafe { munmap_from_ring3(args[0], args[1], direct_map, bkl) },
        // SAFETY: 同上。
        SYS_MPROTECT => unsafe { mprotect_from_ring3(args[0], args[1], args[2], direct_map, bkl) },
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        SYS_SENDMSG => unsafe {
            sendmsg_from_ring3(args[0], args[1], args[2], page_table_root, direct_map, bkl)
        },
        // SAFETY: 同上。
        SYS_RECVMSG => unsafe {
            recvmsg_from_ring3(args[0], args[1], args[2], page_table_root, direct_map, bkl)
        },
        SYS_CLOSE => {
            // **書きで開いたファイルを閉じたら、イメージを装置へ書き戻す（P-c-1）。**
            //
            // **ここを選んだ理由は、`zi` の `:w` が「開く・書く・閉じる」で
            // 1 回の保存になるからである**——**書きのたびに書き戻すと、
            // 1 回の保存で何度も 2MiB を書くことになる。**
            let closed = crate::vfs::with_current_files(|files| {
                files.remove(args[0] as usize).map(|file| {
                    // **パイプとソケットの端なら返す（`ADR-0063` の (b3)、`ADR-0064`）。**
                    // **`remove` が返した `File` は `Copy` で `Drop` を持たないので、ここで
                    // 明示に返す。**
                    file.release_end();
                    file.is_writable_file()
                })
            });
            match closed {
                Ok(true) => {
                    // SAFETY: BKL を保持して入っている（[`syscall_entry`] の契約）。
                    match unsafe { flush_root_image(bkl) } {
                        Ok(()) => 0,
                        Err(errno) => (-errno) as u64,
                    }
                }
                Ok(false) => 0,
                Err(e) => (-errno_for_file_table(e)) as u64,
            }
        }
        SYS_FSTAT => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            unsafe { sys_fstat(args[0], args[1], page_table_root, direct_map) }
        }
        SYS_RT_SIGACTION => {
            // SAFETY: 同上。
            unsafe {
                sys_rt_sigaction(
                    args[0],
                    args[1],
                    args[2],
                    args[3],
                    page_table_root,
                    direct_map,
                )
            }
        }
        SYS_RT_SIGPROCMASK => {
            // SAFETY: 同上。
            unsafe {
                sys_rt_sigprocmask(
                    args[0],
                    args[1],
                    args[2],
                    args[3],
                    page_table_root,
                    direct_map,
                )
            }
        }
        SYS_SIGALTSTACK => {
            // SAFETY: 同上。
            unsafe { sys_sigaltstack(args[0], args[1], page_table_root, direct_map) }
        }
        SYS_SET_TID_ADDRESS => sys_set_tid_address(args[0]),
        SYS_FUTEX => {
            // SAFETY: 同上。`bkl` はいま保持しているガードである（待つ間は解く）。
            unsafe { sys_futex(args, page_table_root, direct_map, bkl) }
        }
        SYS_PRLIMIT64 => {
            // SAFETY: 同上。
            unsafe {
                sys_prlimit64(
                    args[0],
                    args[1],
                    args[2],
                    args[3],
                    page_table_root,
                    direct_map,
                )
            }
        }
        SYS_GETRANDOM => {
            // SAFETY: 同上。
            unsafe { sys_getrandom(args[0], args[1], args[2], page_table_root, direct_map) }
        }
        SYS_UNAME => {
            // SAFETY: 同上。
            unsafe { sys_uname(args[0], page_table_root, direct_map) }
        }
        SYS_READLINK => {
            // SAFETY: 同上。
            unsafe { sys_readlink(args[0], args[1], args[2], page_table_root, direct_map) }
        }
        // SAFETY: 同上。
        SYS_GETCWD => unsafe { getcwd_from_ring3(args[0], args[1], page_table_root, direct_map) },
        // **`pipe` は `pipe2(fds, 0)` と同じ形である**（2026-11-04。Linux も `do_pipe2(fildes, 0)` を呼ぶ）。
        // SAFETY: 同上。
        SYS_PIPE => unsafe { pipe2_from_ring3(args[0], 0, page_table_root, direct_map) },
        // SAFETY: 同上。
        SYS_PIPE2 => unsafe { pipe2_from_ring3(args[0], args[1], page_table_root, direct_map) },
        #[cfg(not(feature = "mremap-unknown-test"))]
        SYS_MREMAP => refuse_mremap(args[0], args[1], args[2], args[3]),
        SYS_PRCTL => sys_prctl(args[0]),
        SYS_FCNTL => sys_fcntl(args[0], args[1], args[2]),
        // **繋いだ相手から受ける `recvfrom` は `read` に `flags` を足した形である**（`ADR-0087`。musl の `recv`——Rust の std の
        // ソケットの `read`——はこれを打つ）。`src_addr`（相手の名前の置き場）は 0 だけ受け、`flags` は [`msg_flags_dont_wait`]
        // が読む（2026-10-19。それまでは 0 だけ受けた）。ソケットでなければ `-ENOTSOCK`。
        // SAFETY: 同上。
        SYS_RECVFROM => unsafe {
            sendto_recvfrom_from_ring3(false, args, page_table_root, direct_map, bkl)
        },
        // **繋いだ相手へ送る `sendto` は `write` に `flags` を足した形である**（宛先を渡す形は、繋がないソケットの
        // ものなので断る）。`flags` は [`msg_flags_dont_wait`] が読む（2026-10-19。それまでは見なかった）。
        // SAFETY: 同上。
        SYS_SENDTO => unsafe {
            sendto_recvfrom_from_ring3(true, args, page_table_root, direct_map, bkl)
        },
        // **`exit_group` は、スレッドが無い間は `exit` と同じである**（この関数の doc。2026-10-06 に足した）。
        SYS_EXIT | SYS_EXIT_GROUP => {
            // **記録するだけである。** Ring 3 へ返らない分岐は `syscall_entry` が
            // 持つ（この関数の doc）。**戻り値は読まれない。**
            //
            // 破壊テスト (S9-b-3-1, user-exit-wrong-status): 終了状態を第 1 引数（RDI）
            // ではなく第 2 引数（RSI）から読む。**`arg4-rcx` と同じ、引数レジスタを
            // 1 本取り違える形である。** `hello` は `exit` の直前に RSI を
            // 触らない（`write` へ渡したバイト列のアドレスが残っている）ので、
            // **0 でない既知の値が終了状態として記録される。**
            #[cfg(not(feature = "user-exit-wrong-status"))]
            let status = args[0];
            #[cfg(feature = "user-exit-wrong-status")]
            let status = args[1];
            state().process_exit_status.store(status, Ordering::SeqCst);
            mark_process_exited();
            // **溜まっている描画を送る（ADR-0047）。**
            //
            // **待たずに終わるプログラムを取りこぼさない**——`cat` と `ls` は
            // 書いて、読まずに終わる。**入力を待つ時点が来ない。**
            //
            // **この経路には判定を設けられない。** **次に読む者が必ず居るので、
            // 掃かなくても1つ後の `read` で送られる**（`zash` が待つ）。
            // **受け皿として置く**——**「誰も読まないまま終わる」形が来たら、
            // ここだけが残る。** **観測できないので、破壊テストも用意しない**
            // （`docs/verification-coverage.md`）。
            if crate::console::foreground_installed() {
                drop(bkl.take());
                crate::console::flush_foreground();
                *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
            }
            0
        }
        // 失敗は -errno（-1..-4095）。**知らない番号は数えて、最後の番号を控える**（2026-10-06。プロセスの終わりの行に
        // 出す。Linux のプログラムが、知らない番号を 1 つも打たずに終わったことを見るため）。
        //
        // **プロセスの最初の 1 回は、その場で 1 行出す**（2026-10-21）。終わらないプログラム（Seinas のコンポジタ）は、
        // 終わりの行が出る前に止められるので、数が読めない。2 回目からは数えるだけである。
        _ => {
            if state().unknown_numbers.fetch_add(1, Ordering::SeqCst) == 0 {
                report_first_unknown_number(number);
            }
            state().last_unknown_number.store(number, Ordering::SeqCst);
            (-ENOSYS) as u64
        }
    }
}

/// プロセスが最初に打った、知らない番号を 1 行出す（2026-10-21）。**別の関数にしてあるのは、入口の枠を広げないため。**
#[inline(never)]
#[cold]
fn report_first_unknown_number(number: u64) {
    serial_line(format_args!(
        "syscall: the first system call the kernel does not know in this process was number {number} (-ENOSYS); \
         later ones are only counted (the count is on the end-of-process line)"
    ));
}

/// 破壊テスト `flush-waits-without-device` の締切（TSC サイクル）。**約 0.3 秒**（実測で TSC は約 3.5GHz）。
///
/// **破壊テストにだけ在る。** **既定のビルドでは、装置が無ければ待たずに戻る。**
#[cfg_attr(not(feature = "flush-waits-without-device"), allow(dead_code))]
const FLUSH_WITHOUT_DEVICE_DEADLINE_CYCLES: u64 = 1_000_000_000;

/// イメージを装置へ書き戻す（P-c-1）。**シェルの文脈から呼ぶ唯一の入口である。**
///
/// # BKL の踊り
///
/// **`ADR-0036` が「BKL を保持したまま眠らない・待たない」と決めている。**
/// **発行だけを BKL 下で行い、解いてから眠る。** **起きたら取り直す。**
/// **形は `spawn_from_ring3` と同じである**（あちらは子が走る間、こちらは
/// 装置が書く間）。
///
/// # 装置は占有で守る
///
/// **BKL を解いている間、他のコアが同じ装置へ入りうる。** **占有のフラグが
/// 止める**（`kernel::virtio::claim`）。**取れなければ `-EBUSY` を返す**
/// ——**止めるより断るほうが観測できる。**
///
/// # 使う者がまだ 1 つである
///
/// **いま断られる形は起きない**——**Ring 3 を走らせているのは前景の 1 本だけで、
/// AP は利用者を走らせていない**（実測。起動ログの `ap_sched_passes=0`）。
/// **それでもフラグを置くのは、解いている間の守りが BKL では作れないからである。**
///
/// # Safety
///
/// `bkl` が、いま保持している BKL のガードであること。
unsafe fn flush_root_image(bkl: &mut Option<crate::bkl::BklGuard>) -> Result<(), i64> {
    // **据えられていなければ書き戻さない（P-c-1）。**
    //
    // **起動シーケンスの中でもユーザープログラムが走り、書きで開いたファイルを閉じる。**
    // **あれらは据える前に走る**——**断ると起動が止まる**（実測。2026-08-28）。
    // **起動シーケンスが最後に自分で書き戻すので、失われるものが無い。**
    if !crate::virtio::installed() {
        // 破壊テスト (HW-d, flush-waits-without-device): **装置が無いのに完了を待つ**（待ちを残した形）。
        // **RAM ディスクで動く VirtualBox では、これが「黙って固まる」形になる**——**完了割り込みは
        // 永遠に来ない。** **締切を置いて止まる形にしてある**（黙る形を、行にして見えるようにする）。
        //
        // **声は panic で出す**——**`syscall.rs` にシリアルポートは無い**（開けると直接シリアルの
        // 許可リストに項目が増える）。**パニックの方針は Halt and Dump である**（`ADR-0004`）。
        if cfg!(feature = "flush-waits-without-device") {
            let started = common::arch::x86_64::read_timestamp_counter();
            while common::arch::x86_64::read_timestamp_counter().wrapping_sub(started)
                < FLUSH_WITHOUT_DEVICE_DEADLINE_CYCLES
            {
                core::hint::spin_loop();
            }
            panic!(
                "fs-image-flush: waited for a completion that cannot come (there is no \
                 virtio-blk device)"
            );
        }
        return Ok(());
    }
    let Some(mut claim) = crate::virtio::claim() else {
        return Err(EBUSY);
    };
    let started = common::arch::x86_64::read_timestamp_counter();
    // **発行は BKL の下で行う。** リングを触るので、同じコアの再入も止める。
    // SAFETY: 呼び出し元契約により BKL を保持している。
    let Some((expected, before, bytes)) = (unsafe { claim.issue_image_write() }) else {
        return Err(EIO);
    };
    // **ここで解く。** 取り直すのは待ち終えてからである。
    drop(bkl.take());
    // SAFETY: BKL は解いてある。`expected` は直前の発行が返した値である。
    let outcome = unsafe { claim.wait_for_image_write(expected, before) };
    *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
    let cycles = common::arch::x86_64::read_timestamp_counter().wrapping_sub(started);
    crate::virtio::note_flush(bytes, cycles);
    match outcome {
        Ok(()) => Ok(()),
        Err(_) => Err(EIO),
    }
}

/// 切り離して起動するスロットから端末へ書いた回数（`ADR-0063` の (b3) の計測）。
static TERMINAL_WRITES_FROM_DETACHED: AtomicU64 = AtomicU64::new(0);

/// `TERMINAL_WRITES_FROM_DETACHED` の値。
pub fn terminal_writes_from_detached() -> u64 {
    TERMINAL_WRITES_FROM_DETACHED.load(Ordering::Relaxed)
}

/// [`SYS_SPAWN_DETACHED`] が子の入場を待ったティック数の最大（計測）。**桁で小さいことを
/// 示すために持つ**（`Wait` を足さない根拠。[`spawn_detached_from_ring3`] の doc）。
static DETACHED_ENTRY_WAIT_TICKS_MAX: AtomicU64 = AtomicU64::new(0);

/// [`SYS_SPAWN_DETACHED`] を通った回数（計測）。
static DETACHED_STARTS: AtomicU64 = AtomicU64::new(0);

/// `DETACHED_ENTRY_WAIT_TICKS_MAX` の値。
pub fn detached_entry_wait_ticks_max() -> u64 {
    DETACHED_ENTRY_WAIT_TICKS_MAX.load(Ordering::Relaxed)
}

/// `DETACHED_STARTS` の値。
pub fn detached_starts() -> u64 {
    DETACHED_STARTS.load(Ordering::Relaxed)
}

/// 待ちの集合を据え、BKL を解いて譲り、起こされたら BKL を取り直す（2026-10-20）。**システムコールの中の眠る所は、どれも
/// ここを通す**（パイプ・ソケット・`accept`・eventfd・timerfd・epoll・`poll`・端末・futex・`flock`・`nanosleep`）。
///
/// # 待ちを据えてから譲るまで
///
/// **呼ぶのはシステムコールの入口の中（IF=0）で、BKL を持っている。** 待つと決めてから `Waiting` を据えるまで BKL を
/// 放さないので、その間に起こす側の合図が入っても取りこぼさない（`ADR-0061`）。**BKL を解いてから譲る**（`ADR-0036`）。
/// 譲る前の枠には `Drop` の要るものを残さない（`crate::task::finish_threads_of_slot` の doc）。
///
/// # プロセスの終わりの印を見る（2026-10-20。`ADR-0085` の Addendum）
///
/// **眠る前と、起きて BKL を取り直した直後に、終わりの印を見る。** 立っていれば [`Woke::ProcessEnded`] を返す——呼び手は、
/// 書き込みも取り出しもせずに `-EINTR` を返す。システムコールの出口（[`syscall_entry`]）が印を見て、主スレッドなら遠征を出て、
/// 池のスレッドなら終える。`-EINTR` は Ring 3 へは届かない。**印を立てた側は、同じスロットの待っているタスクを全部起こす**
/// （`crate::task::wake_waiting_tasks_of_slot`）。眠る前にも見るのは、同じシステムコールの中で 2 度目に眠る形
/// （`recvmsg` の待ちの後の読み）が、印の後に眠り込まないためである。
fn sleep_released(set: crate::task::WaitSet, bkl: &mut Option<crate::bkl::BklGuard>) -> Woke {
    if left_at_process_end(set) {
        return Woke::ProcessEnded;
    }
    crate::task::set_current_waiting_set(set);
    drop(bkl.take());
    crate::task::yield_now();
    *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
    if left_at_process_end(set) {
        Woke::ProcessEnded
    } else {
        Woke::Woken
    }
}

/// 眠りから戻った理由（[`sleep_released`]）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[must_use]
enum Woke {
    /// 起こされた（空振りを含む。呼び手は条件を見直す）。
    Woken,
    /// プロセスを終わらせる印が立っている。**呼び手は、何もせずに `-EINTR` を返す。**
    ProcessEnded,
}

/// 終わりの印が立っていれば、数えて真を返す（[`sleep_released`]）。
fn left_at_process_end(set: crate::task::WaitSet) -> bool {
    // 破壊テスト (2026-10-20, wait-ignores-process-end-test): 終わりの印を見ない。起こされた待ちが条件を見直して眠り直し、確かめの
    // イメージ（wl-exit-group-waits-rust）の主スレッドがパイプで眠ったまま残って、起動が止まる。
    if !process_exited() || cfg!(feature = "wait-ignores-process-end-test") {
        return false;
    }
    crate::task::note_wait_left_at_process_end(set);
    true
}

/// パイプの読み端から読む（`ADR-0063` の (b3)）。**空なら待つ。** 待たない印（`nonblocking`。2026-11-04）が立っていれば、空のとき
/// 待たずに `-EAGAIN` を返す（書き手が居なければ、印に関係なく 0 である）。
///
/// # ウィンドウは構造で閉じている
///
/// **システムコールの入口は、どちらも IF=0 で入る**（`int 0x80` は割り込みゲートが、`syscall` 命令は SFMASK が
/// IF を落とす。`crate::arch::x86_64::system_call_entry`）——**「空だと見てから `Waiting` にする」までに
/// 書き手の起こしは入らない**（`sys_read` の端末の待ちと同じ）。**BKL は解いてから譲る**
/// （`ADR-0036`）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
unsafe fn read_from_pipe(
    pipe: u8,
    nonblocking: bool,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if count == 0 {
        return 0;
    }
    let want = count.min(crate::pipe::PIPE_RING as u64);
    let mut kbuf = [0u8; crate::pipe::PIPE_RING];
    loop {
        // **書き先は、取り出す直前に、毎回確かめる**（2026-10-22。`read_eventfd` と同じ形）。待つ前に確かめた範囲は、
        // 眠っている間（BKL を放している間）に同じプロセスの別のスレッドが `munmap`・`mprotect` しうる。**確かめ・
        // 取り出し・書きの間は BKL を放さない**ので、この 3 つの間に範囲は変わらない。書けなければ、取らずに `-EFAULT`。
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        let Some(slice) =
            (unsafe { validate_user_range_for_write(page_table_root, direct_map, buf, want) })
        else {
            return (-EFAULT) as u64;
        };
        match crate::pipe::read_into(pipe, &mut kbuf[..want as usize]) {
            crate::pipe::ReadOutcome::Bytes(got) => {
                // SAFETY: `slice` はいま確かめた範囲で、確かめてから BKL を放していない。`got` はその長さを越えない。
                let written = unsafe { copy_to_user(&slice, 0, &kbuf[..got]) };
                return written as u64;
            }
            crate::pipe::ReadOutcome::Eof => return 0,
            crate::pipe::ReadOutcome::Empty => {
                if nonblocking {
                    return (-EAGAIN) as u64;
                }
                crate::pipe::note_reader_wait();
                if sleep_released(
                    crate::task::WaitSet::single(crate::task::Wait::PipeReadable { pipe }),
                    bkl,
                ) == Woke::ProcessEnded
                {
                    return (-EINTR) as u64;
                }
            }
        }
    }
}

/// パイプの書き端へ書く（`ADR-0063` の (b3)）。**満杯なら待つ。読み手が居なければ `-EPIPE`。**
///
/// **部分書きである**——**入った数を返す。** **`userlib::write_all` が残りを回す。** 待たない印（`nonblocking`。2026-11-04）が
/// 立っていれば、1 バイトも入らないとき待たずに `-EAGAIN` を返す。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
unsafe fn write_to_pipe(
    pipe: u8,
    nonblocking: bool,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if count == 0 {
        return 0;
    }
    let want = count.min(crate::pipe::PIPE_RING as u64);
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) = (unsafe { validate_user_range(page_table_root, direct_map, buf, want) })
    else {
        return (-EFAULT) as u64;
    };
    let mut kbuf = [0u8; crate::pipe::PIPE_RING];
    // SAFETY: `slice` は検証済みで、`want` はその長さである。
    let read = unsafe { copy_from_user(&mut kbuf[..want as usize], &slice) };
    if read == 0 {
        return (-EFAULT) as u64;
    }
    loop {
        match crate::pipe::write_from(pipe, &kbuf[..read]) {
            crate::pipe::WriteOutcome::Bytes(put) => return put as u64,
            crate::pipe::WriteOutcome::NoReader => return (-EPIPE) as u64,
            crate::pipe::WriteOutcome::Full => {
                if nonblocking {
                    return (-EAGAIN) as u64;
                }
                crate::pipe::note_writer_wait();
                if sleep_released(
                    crate::task::WaitSet::single(crate::task::Wait::PipeWritable { pipe }),
                    bkl,
                ) == Woke::ProcessEnded
                {
                    return (-EINTR) as u64;
                }
            }
        }
    }
}

/// fd がソケットならその状態。**ソケットでなければ `Err(-ENOTSOCK)`、無い fd なら `Err(-EBADF)`。**
fn socket_state_of(fd: u64) -> Result<crate::vfs::SocketState, u64> {
    let found = crate::vfs::with_current_files(|files| {
        files.get(fd as usize).map(|file| file.socket_state())
    });
    match found {
        Ok(Some(state)) => Ok(state),
        Ok(None) => Err((-ENOTSOCK) as u64),
        Err(error) => Err((-errno_for_file_table(error)) as u64),
    }
}

/// fd のソケットに待たない印が立っているか（2026-10-19）。**ソケットでない・無い fd は偽**（状態は
/// [`socket_state_of`] が先に見て断る）。
fn socket_nonblocking_of(fd: u64) -> bool {
    crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(crate::vfs::File::socket_nonblocking)
    })
    .unwrap_or(false)
}

/// 待たない印を立てる・下ろす（`fcntl(F_SETFL)`・`ioctl(FIONBIO)`。2026-10-19）。印を持つのはソケット・eventfd・timerfd・パイプの
/// 端（2026-11-04）である。**ほかの種類では受けて無視し、立てる求めなら名前のある行を出す**——待たない前提で使ったプログラムが止まった
/// とき、原因がすぐ分かるように。
fn set_nonblocking_of(fd: u64, on: bool, by: &str) -> u64 {
    match crate::vfs::with_current_files(|files| files.set_nonblocking(fd as usize, on)) {
        Ok(None) => 0,
        Ok(Some(kind)) => {
            if on {
                report_nonblocking_ignored(fd, kind, by);
            }
            0
        }
        Err(error) => (-errno_for_file_table(error)) as u64,
    }
}

/// ソケットの外へ立てようとした待たない印を、受けて無視した行（2026-10-19）。
#[inline(never)]
#[cold]
fn report_nonblocking_ignored(fd: u64, kind: &str, by: &str) {
    serial_line(format_args!(
        "nonblock-ignored: {by} asked fd {fd} (a {kind}) not to wait; only sockets, eventfds, timerfds and pipe ends honour \
         it, so reads and writes on this fd still wait"
    ));
}

/// 読み書きするストリームの端と、その呼び出しが待つか（2026-10-19）。**[`read_from_socket`] と [`write_to_socket`] が受ける。**
#[derive(Debug, Clone, Copy)]
struct StreamEnd {
    conn: u8,
    side: crate::socket::Side,
    /// 偽なら、空・満杯のとき待たずに `-EAGAIN` を返す（[`socket_call_waits`]）。
    wait: bool,
}

/// ソケットの 1 回の呼び出しが待つか（2026-10-19）。**fd の待たない印も、呼び出しの `MSG_DONTWAIT` も無いときだけ待つ。**
fn socket_call_waits(nonblocking: bool, dont_wait: bool) -> bool {
    // 破壊テスト (2026-10-19, socket-ignores-nonblocking-test): fd の待たない印を見ない。
    let nonblocking = nonblocking && !cfg!(feature = "socket-ignores-nonblocking-test");
    !(nonblocking || dont_wait)
}

/// `send`・`recv` の系統の `flags` を読む（2026-10-19）。**`MSG_DONTWAIT` が立っていれば真を返す。** `MSG_NOSIGNAL` と
/// `MSG_CMSG_CLOEXEC` は受け取った fd の `FD_CLOEXEC` の印に持つ（2026-10-20。`exec` が無いので効き目は無い）。**ほかのビットは、名前のある行を出して
/// `-EINVAL` で断る**（`MSG_PEEK`・`MSG_WAITALL` などを黙って無視すると、待つ・覗くのつもりの呼び手が違う形で進む）。
fn msg_flags_dont_wait(flags: u64, call: &str, fd: u64) -> Result<bool, u64> {
    let unknown = flags & !(MSG_DONTWAIT | MSG_NOSIGNAL | MSG_CMSG_CLOEXEC);
    if unknown != 0 {
        report_msg_flags_refused(call, fd, unknown);
        return Err((-EINVAL) as u64);
    }
    // 破壊テスト (2026-10-19, msg-dontwait-ignored-test): `MSG_DONTWAIT` を見ない。**待つ fd への `recv(MSG_DONTWAIT)` が、
    // 後から書かれたバイトを待って受ける。**
    Ok(flags & MSG_DONTWAIT != 0 && !cfg!(feature = "msg-dontwait-ignored-test"))
}

/// 知らない `flags` を断った行（2026-10-19）。
#[inline(never)]
#[cold]
fn report_msg_flags_refused(call: &str, fd: u64, unknown: u64) {
    serial_line(format_args!(
        "msg-flags-refused: {call} on fd {fd} has flag(s) {unknown:#x} the kernel does not understand; only \
         MSG_DONTWAIT, MSG_NOSIGNAL and MSG_CMSG_CLOEXEC are taken, so the call is -EINVAL"
    ));
}

/// fd が繋がったソケットなら、その接続・側・待たない印（2026-10-19）。**ソケットでなければ `-ENOTSOCK`、繋がっていなければ
/// `-ENOTCONN`、無い fd は `-EBADF`。**
fn socket_stream_of(fd: u64) -> Result<(u8, crate::socket::Side, bool), u64> {
    let state = socket_state_of(fd)?;
    match state {
        crate::vfs::SocketState::Stream { conn, side } => {
            Ok((conn, side, socket_nonblocking_of(fd)))
        }
        _ => Err((-ENOTCONN) as u64),
    }
}

/// [`SYS_RECVFROM`] と [`SYS_SENDTO`] の本体（2026-10-19）。**繋いだ相手との `read`・`write` に、`flags` を足した形である。**
/// `args` は `(fd, buf, len, flags, addr, addrlen)` である。
///
/// **それまでは `read`・`write` へそのまま渡していた**（`recvfrom` は `flags` が 0 の形だけ、`sendto` は `flags` を見なかった）。
/// ソケットでない fd は `-ENOTSOCK` になる（Linux と同じ。以前は `sendto` が普通の `write` として通していた）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn sendto_recvfrom_from_ring3(
    send: bool,
    args: &[u64; 6],
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    let [fd, buf, len, flags, addr, _] = *args;
    // **相手の名前は受けない**（繋いだソケットだけを扱う）。`sendto` の宛先は Linux と同じく `-EISCONN`、`recvfrom` の
    // 名前の置き場は `-EINVAL` のまま（2026-10-19 より前と同じ答え）。
    if addr != 0 {
        return (if send { -EISCONN } else { -EINVAL }) as u64;
    }
    let (conn, side, nonblocking) = match socket_stream_of(fd) {
        Ok(stream) => stream,
        Err(errno) => return errno,
    };
    let call = if send { "sendto" } else { "recvfrom" };
    let dont_wait = match msg_flags_dont_wait(flags, call, fd) {
        Ok(dont_wait) => dont_wait,
        Err(errno) => return errno,
    };
    let wait = socket_call_waits(nonblocking, dont_wait);
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    unsafe {
        if send {
            write_to_socket(
                StreamEnd { conn, side, wait },
                buf,
                len,
                page_table_root,
                direct_map,
                bkl,
            )
        } else {
            read_from_socket(
                StreamEnd { conn, side, wait },
                buf,
                len,
                page_table_root,
                direct_map,
                bkl,
            )
        }
    }
}

/// [`SYS_EVENTFD2`] と [`SYS_EVENTFD`] の本体（2026-10-19）。**eventfd を作り、最小の空き fd に置く。**
///
/// `flags` は `EFD_SEMAPHORE`・`EFD_CLOEXEC`・`EFD_NONBLOCK` を受ける（`EFD_CLOEXEC` は fd の `FD_CLOEXEC` の印に持つ（2026-10-20。`exec` が無いので効き目は無い））。ほかの
/// ビットは `-EINVAL`。表が尽きれば `-ENOMEM`。
#[inline(never)]
fn eventfd_from_ring3(initial: u64, flags: u64) -> u64 {
    if flags & !(EFD_SEMAPHORE | EFD_CLOEXEC | EFD_NONBLOCK) != 0 {
        return (-EINVAL) as u64;
    }
    // **`initval` は `unsigned int` である**（下位 32 ビットを読む）。
    let initial = u64::from(initial as u32);
    let Some(id) = crate::eventfd::create(initial, flags & EFD_SEMAPHORE != 0) else {
        return (-ENOMEM) as u64;
    };
    let inserted = crate::vfs::with_current_files(|files| {
        files.insert_with_cloexec(
            crate::vfs::File::EventFd {
                id,
                nonblocking: flags & EFD_NONBLOCK != 0,
            },
            flags & EFD_CLOEXEC != 0,
        )
    });
    match inserted {
        Ok(fd) => fd as u64,
        Err(error) => {
            crate::eventfd::detach(id);
            (-errno_for_file_table(error)) as u64
        }
    }
}

/// eventfd を読む（2026-10-19）。**8 バイトに満たない置き場は `-EINVAL`。** 値が 0 なら、待たない印があれば `-EAGAIN`、
/// 無ければ書かれるまで待つ（`Wait::EventFdReadable`）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn read_eventfd(
    id: u8,
    nonblocking: bool,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if count < 8 {
        return (-EINVAL) as u64;
    }
    loop {
        match crate::eventfd::readable(id) {
            None => return (-EBADF) as u64,
            Some(true) => {
                // **書き先は、値を取り出す直前に、毎回確かめる**（2026-10-19）。待つ前に確かめた範囲は、眠っている間
                // （BKL を放している間）に同じプロセスの別のスレッドが `munmap`・`mprotect` しうる。**確かめ・取り出し・
                // 書きの間は BKL を放さない**ので、この 3 つの間に範囲は変わらない。書けなければ、値を取らずに `-EFAULT`。
                // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
                let Some(slice) =
                    (unsafe { validate_user_range_for_write(page_table_root, direct_map, buf, 8) })
                else {
                    return (-EFAULT) as u64;
                };
                let Some(crate::eventfd::ReadOutcome::Value(value)) = crate::eventfd::read(id)
                else {
                    // 上で読めると見てから BKL を放していないので、ここへは来ない。
                    return (-EBADF) as u64;
                };
                // SAFETY: `slice` はいま確かめた 8 バイトで、確かめてから BKL を放していない。
                let written = unsafe { copy_to_user(&slice, 0, &value.to_le_bytes()) };
                return written as u64;
            }
            Some(false) => {
                if nonblocking {
                    return (-EAGAIN) as u64;
                }
                crate::eventfd::note_reader_wait();
                if sleep_released(
                    crate::task::WaitSet::single(crate::task::Wait::EventFdReadable { id }),
                    bkl,
                ) == Woke::ProcessEnded
                {
                    return (-EINTR) as u64;
                }
            }
        }
    }
}

/// eventfd へ書く（2026-10-19）。**8 バイトに満たない値は `-EINVAL`。** 値を足すと最大を越えるなら、待たない印があれば
/// `-EAGAIN`、無ければ読まれるまで待つ（`Wait::EventFdWritable`）。`2^64 - 1` は `-EINVAL`。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn write_eventfd(
    id: u8,
    nonblocking: bool,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if count < 8 {
        return (-EINVAL) as u64;
    }
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。`read_user_fixed` は範囲を確かめてから読む。
    let Some(bytes) = (unsafe { read_user_fixed::<8>(page_table_root, direct_map, buf) }) else {
        return (-EFAULT) as u64;
    };
    let add = u64::from_le_bytes(bytes);
    loop {
        match crate::eventfd::write(id, add) {
            None => return (-EBADF) as u64,
            Some(crate::eventfd::WriteOutcome::Added) => return 8,
            Some(crate::eventfd::WriteOutcome::Invalid) => return (-EINVAL) as u64,
            Some(crate::eventfd::WriteOutcome::Full) => {
                if nonblocking {
                    return (-EAGAIN) as u64;
                }
                crate::eventfd::note_writer_wait();
                if sleep_released(
                    crate::task::WaitSet::single(crate::task::Wait::EventFdWritable { id }),
                    bkl,
                ) == Woke::ProcessEnded
                {
                    return (-EINTR) as u64;
                }
            }
        }
    }
}

/// [`SYS_TIMERFD_CREATE`] の本体（2026-10-19）。**止まった timerfd を作り、最小の空き fd に置く。**
///
/// 時計は `CLOCK_MONOTONIC` だけを受ける（ほかは `-EINVAL`。**`CLOCK_REALTIME` は名前のある行を 1 行出して `-EINVAL`**
/// ——壁の時計は持つが、その絶対の締切は打つものが無いので受けない。2026-10-20。`ADR-0090`）。`flags` は
/// `TFD_CLOEXEC`（fd の `FD_CLOEXEC` の印に持つ（2026-10-20。`exec` が無いので効き目は無い））と `TFD_NONBLOCK` を受け、ほかのビットは `-EINVAL`。表が尽きれば `-ENOMEM`。
#[inline(never)]
fn timerfd_create_from_ring3(clockid: u64, flags: u64) -> u64 {
    if clockid == CLOCK_REALTIME {
        refuse_realtime_deadline("timerfd_create");
        return (-EINVAL) as u64;
    }
    if clockid != CLOCK_MONOTONIC || flags & !(TFD_CLOEXEC | TFD_NONBLOCK) != 0 {
        return (-EINVAL) as u64;
    }
    let Some(id) = crate::timerfd::create() else {
        return (-ENOMEM) as u64;
    };
    let inserted = crate::vfs::with_current_files(|files| {
        files.insert_with_cloexec(
            crate::vfs::File::TimerFd {
                id,
                nonblocking: flags & TFD_NONBLOCK != 0,
            },
            flags & TFD_CLOEXEC != 0,
        )
    });
    match inserted {
        Ok(fd) => fd as u64,
        Err(error) => {
            crate::timerfd::detach(id);
            (-errno_for_file_table(error)) as u64
        }
    }
}

/// fd が timerfd なら、その番号と待たない印（2026-10-19）。**無い fd は `-EBADF`、timerfd でなければ `-EINVAL`**（Linux の
/// `timerfd_settime`・`timerfd_gettime` と同じ答え）。
fn timerfd_of(fd: u64) -> Result<(u8, bool), u64> {
    match crate::vfs::with_current_files(|files| {
        files.get(fd as usize).map(crate::vfs::File::timerfd_parts)
    }) {
        Ok(Some(parts)) => Ok(parts),
        Ok(None) => Err((-EINVAL) as u64),
        Err(error) => Err((-errno_for_file_table(error)) as u64),
    }
}

/// timerfd の状態を `struct itimerspec`（`it_interval`、`it_value` の順）にする。残りと間隔はティックから換算する。
fn itimerspec_of(state: crate::timerfd::TimerState, now: u64) -> [u8; ITIMERSPEC_LEN] {
    let hz = u64::from(crate::machine::pc::timer_frequency_hz());
    let (remaining, interval) = state.remaining(now);
    let timespec = |ticks: u64| {
        let (sec, nsec) = common::time::timespec_from_ticks(ticks, hz);
        timespec_bytes(&Timespec {
            sec: sec as i64,
            nsec: nsec as i64,
        })
    };
    let mut out = [0u8; ITIMERSPEC_LEN];
    out[..TIMESPEC_LEN].copy_from_slice(&timespec(interval));
    out[TIMESPEC_LEN..].copy_from_slice(&timespec(remaining));
    out
}

/// [`SYS_TIMERFD_SETTIME`] の本体（2026-10-19）。`args` は `(fd, flags, new_value, old_value)` である。
///
/// - `flags` は 0（相対）と `TFD_TIMER_ABSTIME`（`CLOCK_MONOTONIC` の絶対の時刻）を受け、ほかは `-EINVAL`。
/// - `it_value` が 0 なら止める。**締切はティックに切り上げる**（`common::time::ticks_for_duration`。`nanosleep` と同じ）。
///   絶対の時刻が過ぎていれば、すぐ満了する。`it_interval` が 0 でなければ、その間隔で満了し続ける。
/// - `old_value` が NULL でなければ、前の状態を書く（書けるかは、据える前に確かめる）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn timerfd_settime_from_ring3(
    args: &[u64; 6],
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let [fd, flags, new_value, old_value, _, _] = *args;
    let (id, _) = match timerfd_of(fd) {
        Ok(parts) => parts,
        Err(errno) => return errno,
    };
    if flags & !TFD_TIMER_ABSTIME != 0 {
        return (-EINVAL) as u64;
    }
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。`read_user_fixed` は範囲を確かめてから読む。
    let Some(raw) =
        (unsafe { read_user_fixed::<ITIMERSPEC_LEN>(page_table_root, direct_map, new_value) })
    else {
        return (-EFAULT) as u64;
    };
    let mut interval_raw = [0u8; TIMESPEC_LEN];
    interval_raw.copy_from_slice(&raw[..TIMESPEC_LEN]);
    let mut value_raw = [0u8; TIMESPEC_LEN];
    value_raw.copy_from_slice(&raw[TIMESPEC_LEN..]);
    let interval = parse_timespec(&interval_raw);
    let value = parse_timespec(&value_raw);
    let hz = u64::from(crate::machine::pc::timer_frequency_hz());
    let (Ok(interval_ticks), Ok(value_ticks)) = (
        common::time::ticks_for_duration(interval.sec, interval.nsec, hz),
        common::time::ticks_for_duration(value.sec, value.nsec, hz),
    ) else {
        return (-EINVAL) as u64;
    };
    // **前の状態を書く先は、据える前に確かめる**（据えてから書けないと分かっても、戻せないため）。確かめてから書くまで
    // BKL を放さない。
    let old_slot = if old_value != 0 {
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        match unsafe {
            validate_user_range_for_write(
                page_table_root,
                direct_map,
                old_value,
                ITIMERSPEC_LEN as u64,
            )
        } {
            Some(slice) => Some(slice),
            None => return (-EFAULT) as u64,
        }
    } else {
        None
    };
    let now = crate::arch::x86_64::monotonic_ticks();
    let stopped = value.sec == 0 && value.nsec == 0;
    let deadline = if stopped {
        None
    } else if flags & TFD_TIMER_ABSTIME != 0 {
        Some(value_ticks)
    } else {
        Some(now.saturating_add(value_ticks))
    };
    let Some(old) = crate::timerfd::set(id, deadline, interval_ticks) else {
        return (-EBADF) as u64;
    };
    if let Some(slice) = old_slot {
        // SAFETY: `slice` は上で確かめた 32 バイトで、確かめてから BKL を放していない。
        unsafe { copy_to_user(&slice, 0, &itimerspec_of(old, now)) };
    }
    0
}

/// [`SYS_TIMERFD_GETTIME`] の本体（2026-10-19）。**次の満了までの残りと間隔を `struct itimerspec` で書く。**
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn timerfd_gettime_from_ring3(
    fd: u64,
    curr_value: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let (id, _) = match timerfd_of(fd) {
        Ok(parts) => parts,
        Err(errno) => return errno,
    };
    let Some(state) = crate::timerfd::state(id) else {
        return (-EBADF) as u64;
    };
    let out = itimerspec_of(state, crate::arch::x86_64::monotonic_ticks());
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。`write_user_fixed` は範囲を確かめてから書く。
    if !unsafe { write_user_fixed(page_table_root, direct_map, curr_value, &out) } {
        return (-EFAULT) as u64;
    }
    0
}

/// timerfd を読む（2026-10-19）。**8 バイトに満たない置き場は `-EINVAL`。** 満了の回数を返して 0 に戻す。満了がまだなら、
/// 待たない印があれば `-EAGAIN`、無ければ満了するか `timerfd_settime` で据え直されるまで待つ。
///
/// **待ちの集合は 2 本である**——`Wait::TimerFdReadable`（据え直しと、最後のコピーを閉じたとき）と、腕が立っていれば
/// その締切の `Wait::Timer`（ティックの `wake_expired_timers` が起こす。ティックの道には何も足さない）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn read_timerfd(
    id: u8,
    nonblocking: bool,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if count < 8 {
        return (-EINVAL) as u64;
    }
    loop {
        let now = crate::arch::x86_64::monotonic_ticks();
        let Some(state) = crate::timerfd::state(id) else {
            return (-EBADF) as u64;
        };
        if state.expirations(now) > 0 {
            // **書き先は、回数を取り出す直前に確かめる**（`read_eventfd` と同じ理由。確かめ・取り出し・書きの間は BKL を
            // 放さない）。書けなければ、回数を取らずに `-EFAULT`。
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            let Some(slice) =
                (unsafe { validate_user_range_for_write(page_table_root, direct_map, buf, 8) })
            else {
                return (-EFAULT) as u64;
            };
            let Some(expirations) = crate::timerfd::take(id, now) else {
                return (-EBADF) as u64;
            };
            // SAFETY: `slice` はいま確かめた 8 バイトで、確かめてから BKL を放していない。
            let written = unsafe { copy_to_user(&slice, 0, &expirations.to_le_bytes()) };
            return written as u64;
        }
        if nonblocking {
            return (-EAGAIN) as u64;
        }
        crate::timerfd::note_reader_wait();
        let mut set = crate::task::WaitSet::empty();
        set.push(crate::task::Wait::TimerFdReadable { id });
        if let Some(deadline) = state.deadline() {
            set.push(crate::task::Wait::Timer { deadline });
        }
        if sleep_released(set, bkl) == Woke::ProcessEnded {
            return (-EINTR) as u64;
        }
    }
}

/// [`SYS_EPOLL_CREATE1`] の本体（2026-10-19。`ADR-0088`）。**空の epoll を作り、最小の空き fd に置く。** `flags` は
/// `EPOLL_CLOEXEC`（fd の `FD_CLOEXEC` の印に持つ（2026-10-20。`exec` が無いので効き目は無い））だけを受け、ほかのビットは `-EINVAL`。表が尽きれば `-ENOMEM`。
#[inline(never)]
fn epoll_create_from_ring3(flags: u64) -> u64 {
    if flags & !EPOLL_CLOEXEC != 0 {
        return (-EINVAL) as u64;
    }
    let Some(id) = crate::epoll::create() else {
        return (-ENOMEM) as u64;
    };
    match crate::vfs::with_current_files(|files| {
        files.insert_with_cloexec(crate::vfs::File::Epoll { id }, flags & EPOLL_CLOEXEC != 0)
    }) {
        Ok(fd) => fd as u64,
        Err(error) => {
            crate::epoll::detach(id);
            (-errno_for_file_table(error)) as u64
        }
    }
}

/// fd が epoll なら、その番号（2026-10-19）。**無い fd は `-EBADF`、epoll でなければ `-EINVAL`**（Linux と同じ答え）。
fn epoll_of(fd: u64) -> Result<u8, u64> {
    match crate::vfs::with_current_files(|files| {
        files.get(fd as usize).map(crate::vfs::File::epoll_id)
    }) {
        Ok(Some(id)) => Ok(id),
        Ok(None) => Err((-EINVAL) as u64),
        Err(error) => Err((-errno_for_file_table(error)) as u64),
    }
}

/// `epoll_ctl` で受ける `events` のビット。**`EPOLLET` は受けない**（名前のある行を出して `-EINVAL`）。`EPOLLEXCLUSIVE`・
/// `EPOLLWAKEUP` は受けて見ない（起こすのは全部の待ちで、眠りを妨げる仕組みも無い）。知らないビットは Linux と同じく
/// 黙って持つ（返すときは準備のビットと突き合わせるので、出てこない）。
fn epoll_events_ok(events: u32, fd: u64) -> bool {
    if events & crate::epoll::EPOLLET != 0 {
        report_epollet_refused(fd);
        return false;
    }
    true
}

/// `EPOLLET` を断った行（2026-10-19）。
#[inline(never)]
#[cold]
fn report_epollet_refused(fd: u64) {
    serial_line(format_args!(
        "epollet-refused: epoll_ctl was asked to watch fd {fd} edge-triggered (EPOLLET); only level-triggered and \
         EPOLLONESHOT entries are kept, so the call is -EINVAL"
    ));
}

/// [`SYS_EPOLL_CTL`] の本体（2026-10-19。`ADR-0088`）。`args` は `(epfd, op, fd, event)` である。
///
/// - `EPOLL_CTL_ADD`・`EPOLL_CTL_MOD` は `struct epoll_event`（12 バイト。packed）を読む。`EPOLL_CTL_DEL` は読まない。
/// - 見張れない種類（普通のファイル・端末・共有メモリー・画面・繋がっていないソケット）は `-EPERM`。
/// - 自分自身は `-EINVAL`、輪と長すぎる鎖は `-ELOOP`、同じ組は `-EEXIST`、無い組は `-ENOENT`、項目が尽きたら `-ENOSPC`。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn epoll_ctl_from_ring3(
    args: &[u64; 6],
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let [epfd, op, fd, event, _, _] = *args;
    let id = match epoll_of(epfd) {
        Ok(id) => id,
        Err(errno) => return errno,
    };
    let source = match crate::vfs::with_current_files(|files| {
        files.get(fd as usize).map(crate::vfs::File::epoll_source)
    }) {
        Ok(Some(source)) => source,
        Ok(None) => return (-EPERM) as u64,
        Err(error) => return (-errno_for_file_table(error)) as u64,
    };
    let fd32 = fd as u32;
    let result = match op {
        EPOLL_CTL_ADD | EPOLL_CTL_MOD => {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。`read_user_fixed` は範囲を確かめてから読む。
            let Some(raw) =
                (unsafe { read_user_fixed::<EPOLL_EVENT_LEN>(page_table_root, direct_map, event) })
            else {
                return (-EFAULT) as u64;
            };
            let events = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            let mut data = [0u8; 8];
            data.copy_from_slice(&raw[4..12]);
            let data = u64::from_le_bytes(data);
            if !epoll_events_ok(events, fd) {
                return (-EINVAL) as u64;
            }
            if op == EPOLL_CTL_ADD {
                crate::epoll::add(id, source, fd32, events, data)
            } else {
                crate::epoll::modify(id, source, fd32, events, data)
            }
        }
        EPOLL_CTL_DEL => crate::epoll::delete(id, source, fd32),
        _ => return (-EINVAL) as u64,
    };
    match result {
        Ok(()) => 0,
        Err(crate::epoll::CtlError::NoEpoll) => (-EBADF) as u64,
        Err(crate::epoll::CtlError::SelfAdd) => (-EINVAL) as u64,
        Err(crate::epoll::CtlError::Exists) => (-EEXIST) as u64,
        Err(crate::epoll::CtlError::NotFound) => (-ENOENT) as u64,
        Err(crate::epoll::CtlError::Loop) => (-ELOOP) as u64,
        Err(crate::epoll::CtlError::NoSpace) => (-ENOSPC) as u64,
    }
}

/// epoll のリーフのオブジェクトの、今の準備のビット（2026-10-19。`ADR-0088`）。**取らずに覗くだけである**——ここで状態を
/// 変えない。入れ子の epoll は `crate::epoll::Table` が辿るので、ここへは来ない。
fn epoll_leaf_bits(source: crate::epoll::Source, now: u64) -> u32 {
    use crate::epoll::{Source, EPOLLERR, EPOLLHUP, EPOLLIN, EPOLLOUT, EPOLLRDHUP};
    let bit = |on: bool, bit: u32| if on { bit } else { 0 };
    match source {
        Source::Listener { listener } => bit(crate::socket::acceptable(listener), EPOLLIN),
        Source::Stream { conn, side } => {
            let side = if side == crate::socket::Side::Client as u8 {
                crate::socket::Side::Client
            } else {
                crate::socket::Side::Server
            };
            let poll = crate::socket::poll_stream(conn, side);
            if poll.gone {
                return EPOLLERR | EPOLLHUP;
            }
            bit(poll.readable, EPOLLIN)
                | bit(poll.writable, EPOLLOUT)
                | bit(poll.peer_closed, EPOLLRDHUP | EPOLLHUP)
        }
        Source::PipeRead { pipe } => {
            let (has_data, no_writer) = crate::pipe::poll_read_end(pipe);
            bit(has_data, EPOLLIN) | bit(no_writer, EPOLLHUP)
        }
        Source::PipeWrite { pipe } => {
            let (writable, no_reader) = crate::pipe::poll_write_end(pipe);
            bit(writable, EPOLLOUT) | bit(no_reader, EPOLLERR)
        }
        Source::EventFd { id } => match crate::eventfd::poll(id) {
            Some((readable, writable)) => bit(readable, EPOLLIN) | bit(writable, EPOLLOUT),
            None => 0,
        },
        Source::TimerFd { id } => {
            crate::timerfd::state(id).map_or(0, |state| bit(state.expirations(now) > 0, EPOLLIN))
        }
        Source::Input { .. } => bit(crate::input::has_raw_events(), EPOLLIN),
        Source::Epoll { .. } => 0,
    }
}

/// 1 回の `epoll_pwait` で返す件数の上限（2026-10-19）。**`maxevents` がこれより大きくても、ここまでで返す**——レベル
/// トリガーなので、残りは次の呼び出しで返る。
const EPOLL_BATCH: usize = 32;

/// [`SYS_EPOLL_PWAIT`] と [`SYS_EPOLL_WAIT`] の本体（2026-10-19。`ADR-0088`）。`args` は
/// `(epfd, events, maxevents, timeout, sigmask, sigsetsize)` である（`epoll_wait` は後ろの 2 つを持たない）。
///
/// - `maxevents` が 0 以下なら `-EINVAL`。`timeout`（ミリ秒）が負なら待ち続け、0 なら待たず、正ならティックに切り上げた
///   締切まで待つ。
/// - `sigmask` が NULL でなければ、受けて無視する（シグナルは配送しないので、マスクを換えてもどの道も変わらない）。ただし
///   `sigsetsize` が 8 でなければ `-EINVAL`（Linux と同じ）。
/// - **返すものがあれば、`events` の書き先をその直前に確かめる。** 書けなければ、ONESHOT の項目も止めずに `-EFAULT`。
///   確かめ・集め直し・書きの間は BKL を放さないので、確かめた範囲は変わらない（待つ前に確かめた範囲へ、待った後に
///   書かない）。
/// - 何も無ければ、待ちの集合に `Epoll` と、辿れる timerfd と `timeout` の締切の早いほうの `Timer`、入力が辿れれば
///   `Keyboard` を入れて眠る。**問い合わせから待ちを据えるまで BKL を放さない**——状態を変える側はどれも BKL の内側で
///   変えるので、問い合わせより前に変われば問い合わせが見つけ、待ちを据えた後なら変える側が起こす（`ADR-0061`）。
/// - 起きたら、プロセスの終わりの印を見る（立っていれば `-EINTR`。戻りの道でスレッドが終わる）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。`bkl` は今持っているガードであること。
#[inline(never)]
unsafe fn epoll_wait_from_ring3(
    args: &[u64; 6],
    pwait: bool,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    let [epfd, events, maxevents, timeout, sigmask, sigsetsize] = *args;
    let maxevents = maxevents as i32;
    if maxevents <= 0 {
        return (-EINVAL) as u64;
    }
    if pwait && sigmask != 0 && sigsetsize != 8 {
        return (-EINVAL) as u64;
    }
    let id = match epoll_of(epfd) {
        Ok(id) => id,
        Err(errno) => return errno,
    };
    let timeout = timeout as i32;
    let deadline = if timeout > 0 {
        let hz = u64::from(crate::machine::pc::timer_frequency_hz());
        let ms = timeout as i64;
        let ticks =
            common::time::ticks_for_duration(ms / 1000, (ms % 1000) * 1_000_000, hz).unwrap_or(0);
        Some(crate::arch::x86_64::monotonic_ticks().saturating_add(ticks))
    } else {
        None
    };
    let capacity = (maxevents as usize).min(EPOLL_BATCH);
    let mut waited = false;
    loop {
        let now = crate::arch::x86_64::monotonic_ticks();
        let leaf = |source| epoll_leaf_bits(source, now);
        let mut ready = [crate::epoll::Ready::default(); EPOLL_BATCH];
        let Some(count) = crate::epoll::collect(id, &mut ready[..capacity], false, &leaf) else {
            return (-EBADF) as u64;
        };
        if count > 0 {
            // **書き先は、返す直前に確かめる。** 書けなければ何も変えずに `-EFAULT`。
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            let Some(slice) = (unsafe {
                validate_user_range_for_write(
                    page_table_root,
                    direct_map,
                    events,
                    (count * EPOLL_EVENT_LEN) as u64,
                )
            }) else {
                return (-EFAULT) as u64;
            };
            // **確かめてから BKL を放していないので、集め直しても同じ件数になる。** ここで ONESHOT の項目を止める。
            let count = crate::epoll::collect(id, &mut ready[..count], true, &leaf).unwrap_or(0);
            let mut raw = [0u8; EPOLL_BATCH * EPOLL_EVENT_LEN];
            for (index, item) in ready[..count].iter().enumerate() {
                let at = index * EPOLL_EVENT_LEN;
                raw[at..at + 4].copy_from_slice(&item.events.to_le_bytes());
                raw[at + 4..at + 12].copy_from_slice(&item.data.to_le_bytes());
            }
            // SAFETY: `slice` はいま確かめた範囲で、確かめてから BKL を放していない。
            unsafe { copy_to_user(&slice, 0, &raw[..count * EPOLL_EVENT_LEN]) };
            if waited {
                crate::epoll::note_ended_by(&ready[..count]);
            }
            return count as u64;
        }
        if timeout == 0 || deadline.is_some_and(|deadline| now >= deadline) {
            return 0;
        }
        let hints = crate::epoll::wait_hints(id, &|timer| crate::timerfd::state(timer)?.deadline());
        let mut set = crate::task::WaitSet::empty();
        set.push(crate::task::Wait::Epoll);
        let timer = match (hints.timer_deadline, deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(deadline) = timer {
            set.push(crate::task::Wait::Timer { deadline });
        }
        if hints.input {
            set.push(crate::task::Wait::Keyboard);
        }
        crate::epoll::note_wait();
        waited = true;
        // **起きたら、プロセスの終わりの印を見る**（[`sleep_released`]。2026-10-20 から、印を立てた側が epoll の待ちも起こす）。
        if sleep_released(set, bkl) == Woke::ProcessEnded {
            return (-EINTR) as u64;
        }
    }
}

/// `sockaddr_un` を読み、名前を `name` へコピーする。**長さを返す。失敗は `-errno`。**
///
/// **`sun_path` の先頭から最初の NUL まで、または `addrlen - 2` までが名前である**（Linux の形）。
/// **空と抽象名（先頭 NUL）は `-EINVAL`、`NAME_MAX` を超えれば `-ENAMETOOLONG`。**
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
unsafe fn read_socket_name(
    addr: u64,
    addrlen: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    name: &mut [u8; crate::socket::NAME_MAX],
) -> Result<usize, i64> {
    if !(2..=SOCKADDR_UN_LEN).contains(&addrlen) {
        return Err(EINVAL);
    }
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) = (unsafe { validate_user_range(page_table_root, direct_map, addr, addrlen) })
    else {
        return Err(EFAULT);
    };
    let mut raw = [0u8; SOCKADDR_UN_LEN as usize];
    // SAFETY: `slice` は検証済みで、`addrlen` はその長さである。
    let read = unsafe { copy_from_user(&mut raw[..addrlen as usize], &slice) };
    if read != addrlen as usize {
        return Err(EFAULT);
    }
    // **欄から読むのは abi の `parse_sockaddr_un` で、断るかどうかを決めるのはここである**（`ADR-0071` の決定 1 の 2 で
    // 分けた。2026-09-30）。**`addrlen` は上で 2 以上と確かめてあるので、読めないことは無い。**
    let Some(address) = parse_sockaddr_un(&raw[..addrlen as usize]) else {
        return Err(EINVAL);
    };
    if address.family != AF_UNIX as u16 {
        return Err(EINVAL);
    }
    let len = address.path.len();
    if len == 0 {
        return Err(EINVAL);
    }
    if len > crate::socket::NAME_MAX {
        return Err(ENAMETOOLONG);
    }
    name[..len].copy_from_slice(address.path);
    Ok(len)
}

/// [`SYS_SOCKET`] の本体。**`AF_UNIX` の `SOCK_STREAM` だけを受け、繋がっていない
/// ソケットを最小の空き fd に置く。**
///
/// **番号と `sockaddr_un` の配置は Linux から採る**
/// （`ADR-0020`。**私物にしない**——**パイプの入口が私物だったのは `spawn` の形に付いたからで、
/// ソケットは Linux の形そのものが在る**）。
///
/// **受けるのは `socket(AF_UNIX, SOCK_STREAM, 0)` と、それに `SOCK_CLOEXEC`・`SOCK_NONBLOCK` を付けた形である**
/// （`ADR-0087`。`SOCK_CLOEXEC` は fd の `FD_CLOEXEC` の印に持つ（2026-10-20。`exec` が無いので効き目は無い）。Rust の std と wayland-server は必ず付ける）。
/// **`SOCK_NONBLOCK` は、fd に待たない印を立てる**（2026-10-19。それまでは `-EINVAL` で断っていた）。
#[inline(never)]
fn socket_from_ring3(domain: u64, kind: u64, protocol: u64) -> u64 {
    if domain != AF_UNIX {
        return (-EAFNOSUPPORT) as u64;
    }
    if kind & SOCK_TYPE_MASK != SOCK_STREAM
        || kind & !SOCK_TYPE_MASK & !(SOCK_CLOEXEC | SOCK_NONBLOCK) != 0
    {
        return (-EINVAL) as u64;
    }
    if protocol != 0 {
        return (-EPROTONOSUPPORT) as u64;
    }
    let inserted = crate::vfs::with_current_files(|files| {
        files.insert_with_cloexec(
            crate::vfs::File::Socket {
                state: crate::vfs::SocketState::Unbound,
                nonblocking: kind & SOCK_NONBLOCK != 0,
            },
            kind & SOCK_CLOEXEC != 0,
        )
    });
    match inserted {
        Ok(fd) => fd as u64,
        Err(error) => (-errno_for_file_table(error)) as u64,
    }
}

/// 1 回の入力読みで返す最大バイト数（`ADR-0066` の Y-a）。**イベントの整数倍**
/// （4 つ。[`INPUT_EVENT_LEN`] × 4）。
const INPUT_READ_MAX: usize = 96;

/// [`SYS_OPEN_INPUT`] の本体（`ADR-0066` の Y-a）。**前景の持ち主にだけ入力の生イベントの
/// fd を渡す。**
///
/// **前景の持ち主でなければ `-EBADF`**（開く時点の1箇所で守る。`ADR-0066` の
/// 「入力 fd の前景の関所」）。
///
/// # 前景の関所は開く時点の 1 箇所
///
/// **呼んだ者が前景の系統でなければ `-EBADF`**（`crate::input::caller_is_foreground`。**Y-a では
/// 大域の `foreground_is_claimed` を見ていた**——Y-c で直した）。**前景は
/// プログラムの実行の間ずっと持たれる**ので、fd が前景より長生きしない。**`SCM_RIGHTS` は
/// shm とパイプの端の fd だけを運ぶので、この fd は相手の表へコピーされない**（`ADR-0066` の「前景の関所」）。
#[inline(never)]
fn open_input_from_ring3() -> u64 {
    // **呼んだ者が前景の系統かを見る（Y-c で直した）。** **Y-a では大域の目印を見ていたので、
    // 切り離して起動した 1 本でも開けた**（`crate::input::caller_is_foreground` の doc）。
    if !crate::input::caller_is_foreground() {
        return (-EBADF) as u64;
    }
    // **開いた回ごとに番号を取る**（2026-10-19。`crate::input::open_handle`。epoll の項目を開いた回ごとに分ける）。
    let Some(open) = crate::input::open_handle() else {
        return (-ENOMEM) as u64;
    };
    let inserted =
        crate::vfs::with_current_files(|files| files.insert(crate::vfs::File::Input { open }));
    match inserted {
        Ok(fd) => fd as u64,
        Err(error) => {
            crate::input::detach_handle(open);
            (-errno_for_file_table(error)) as u64
        }
    }
}

/// 入力の生イベントを読む（`ADR-0066` の Y-a）。**`read` が `File::Input` に当たったときの経路。**
///
/// **端末の `read(0)` と同じ踊り**——**溜まっていなければ `Wait::Keyboard` で待つ。** **待つ条件も
/// 端末と同じ**（前景が据えられ、スクリプトが駆動していないとき）。**違うのは、復号済みバイトではなく
/// `struct input_event` を返すことだけである。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn read_input_events(
    buf: u64,
    count: u64,
    waiting: Waiting,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if count == 0 {
        return 0;
    }
    // **イベント 1 つに満たない要求は断る**（半端なイベントは返せない）。
    if count < INPUT_EVENT_LEN as u64 {
        return (-EINVAL) as u64;
    }
    let want = count.min(INPUT_READ_MAX as u64);
    // **イベントの整数倍に切り下げる。**
    let cap = (want as usize / INPUT_EVENT_LEN) * INPUT_EVENT_LEN;
    let mut kbuf = [0u8; INPUT_READ_MAX];
    let (slice, got) = loop {
        // **書き先は、取り出す直前に、毎回確かめる**（2026-10-22。`read_eventfd` と同じ形）。待つ前に確かめた範囲は、
        // 眠っている間（BKL を放している間）に同じプロセスの別のスレッドが `munmap`・`mprotect` しうる。**確かめ・
        // 取り出し・書きの間は BKL を放さない**ので、この 3 つの間に範囲は変わらない。書けなければ、取らずに `-EFAULT`。
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        let Some(slice) = (unsafe {
            validate_user_range_for_write(page_table_root, direct_map, buf, cap as u64)
        }) else {
            return (-EFAULT) as u64;
        };
        let got = crate::input::read_events(&mut kbuf[..cap]);
        if got != 0 {
            break (slice, got);
        }
        // **待つ条件は端末と同じ**（`sys_read` の端末分岐の doc）。**据えられていない・スクリプトが
        // 駆動している間は待たない**——**起動シーケンスとスクリプトのグループが止まらないように。**
        // **`readv` の 2 本目より後の置き場も待たない**（2026-12-13。[`Waiting::Never`]）。
        if waiting == Waiting::Never || !crate::console::foreground_installed() {
            return (-EAGAIN) as u64;
        }
        if crate::input::script_drives_input() {
            return (-EAGAIN) as u64;
        }
        // 破壊テスト (Y-a, input-read-never-waits): 待たずに `-EAGAIN` を返す。**回して待つ形へ戻る**
        // ——**判定「打鍵で起きる」が落ちる。**
        #[cfg(feature = "input-read-never-waits")]
        return (-EAGAIN) as u64;
        #[cfg(not(feature = "input-read-never-waits"))]
        {
            match wait_for_keyboard(bkl) {
                KeyboardWait::Again => continue,
                // **前景を失った。** 待ち続けない。
                KeyboardWait::ForegroundLost => return (-EBADF) as u64,
                KeyboardWait::ProcessEnded => return (-EINTR) as u64,
            }
        }
    };
    // SAFETY: `slice` は取り出す直前に確かめた範囲で、確かめてから BKL を放していない。`got` は `cap` を越えない。
    let written = unsafe { copy_to_user(&slice, 0, &kbuf[..got]) };
    written as u64
}

/// [`SYS_OPEN_SCREEN`] の本体（`ADR-0066` の Y-c）。**前景の系統にだけ画面の fd を渡し、図形モードへ入る。**
///
/// **呼んだ者が前景の系統でなければ `-EBADF`**（`crate::input::caller_is_foreground`）。
/// **既に誰かが図形モードなら `-EBUSY`、画面が無ければ `-ENODEV`。**
///
/// # 前景の関所は開く時点の 1 箇所
///
/// **[`open_input_from_ring3`] と同じ形である**——**呼んだ者が前景の系統でなければ `-EBADF`。**
/// **fd は前景より長生きしない**（前景はプログラムの実行の間ずっと持たれる）**し、`SCM_RIGHTS` は
/// shm とパイプの端の fd だけを運ぶので相手の表へコピーされない。**
///
/// # 表に入らなければ抜ける
///
/// **図形モードへ入ってから fd を表へ入れる。** **入らなければ（`-EMFILE`）すぐ抜ける**——
/// **fd の無い図形モードを残すと、誰も抜けさせられない。**
fn open_screen_from_ring3(by: ScreenOpenedBy) -> u64 {
    if !crate::input::caller_is_foreground() {
        return (-EBADF) as u64;
    }
    let entered = match by {
        ScreenOpenedBy::PrivateNumber => crate::console::enter_graphics(),
        ScreenOpenedBy::DevFb0 { .. } => {
            crate::console::enter_graphics_via_fb0(crate::arch::x86_64::monotonic_ticks())
        }
    };
    match entered {
        Ok(_) => {}
        Err(crate::console::GraphicsError::NoConsole) => return (-ENODEV) as u64,
        Err(crate::console::GraphicsError::Busy) => return (-EBUSY) as u64,
    }
    // **`/dev/fb0` を `O_CLOEXEC` で開いたなら、`FD_CLOEXEC` の印を立てる**（2026-10-20）。
    let cloexec = matches!(by, ScreenOpenedBy::DevFb0 { cloexec: true });
    let inserted = crate::vfs::with_current_files(|files| {
        files.insert_with_cloexec(crate::vfs::File::Screen, cloexec)
    });
    match inserted {
        Ok(fd) => fd as u64,
        Err(error) => {
            crate::console::leave_graphics();
            (-errno_for_file_table(error)) as u64
        }
    }
}

/// 画面の fd を、どの道で開いたか（2026-10-07。`ADR-0083`）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScreenOpenedBy {
    /// `SYS_OPEN_SCREEN`（ZeikOS 独自の番号）。利用者が `FBIOZPRESENT` で矩形をコピーする。
    PrivateNumber,
    /// `open("/dev/fb0")`（Linux の fbdev の道）。カーネルが間隔ごとに全体をコピーする。`cloexec` は `O_CLOEXEC` で開いたか
    /// （fd の `FD_CLOEXEC` の印。2026-10-20）。
    DevFb0 { cloexec: bool },
}

/// Linux の fbdev の装置のパス。
const DEV_FB0: &[u8] = b"/dev/fb0";

/// `/dev/fb0` のバックバッファを画面へ転送する間隔（タイマのティック。50 ms = 20 Hz。2026-10-07。`ADR-0083`）。
/// **全面の転送は KVM で約 5M サイクル（約 1.5 ms）、TCG ではその数倍**なので、20 Hz なら CPU 時間の数パーセントである
/// （実測は `docs/verification-coverage.md`）。利用者が見る遅れは最大でこの間隔。
pub const FB0_PRESENT_INTERVAL_TICKS: u64 = crate::machine::pc::timer_frequency_hz() as u64 / 20;

/// fd が画面か（`ADR-0066` の Y-c）。**表の中身で見る**（番号では分けない）。
fn is_screen_fd(fd: u64) -> bool {
    crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .map(|file| file.is_screen())
            .unwrap_or(false)
    })
}

/// 画面の fd への `ioctl`（`ADR-0066` の Y-c）。**画面の fd でなければ `None`**（`sys_ioctl` へ回す）。
///
/// - [`FBIOGET_VSCREENINFO`]——`struct fb_var_screeninfo`（Linux の配置）
/// - [`FBIOGET_FSCREENINFO`]——`struct fb_fix_screeninfo`（Linux の配置）
/// - [`FBIOZPRESENT`]——`struct drm_clip_rect` の矩形を MMIO へコピーする（ZeikOS 独自）
///
/// **それ以外は `-ENOTTY`**（Linux の fbdev と同じ）。
///
/// # BKL を解いてコピーする
///
/// **全面の転送は 5.05M サイクル掛かる**（`crate::console::flush_foreground` の doc）。**保持したまま
/// コピーすると、その間もう一方のコアがカーネルへ入れない**（`ADR-0023` の Addendum）。
///
/// # 深い枠にコピーを置かない
///
/// **`#[inline(never)]` である**——**160 バイトの構造体は `dispatch` の枠に乗らない**（`ADR-0066` の Q4）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn screen_ioctl_from_ring3(
    fd: u64,
    request: u64,
    arg: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> Option<u64> {
    if !is_screen_fd(fd) {
        return None;
    }
    let Some(surface) = crate::console::graphics_surface() else {
        return Some((-ENODEV) as u64);
    };
    let bgr = matches!(surface.format, common::boot_info::PixelFormat::Bgr);
    match request {
        FBIOGET_VSCREENINFO => {
            let out = fb_var_screeninfo_bytes(&screen_var_info(surface.width, surface.height, bgr));
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            let Some(slice) = (unsafe {
                validate_user_range_for_write(page_table_root, direct_map, arg, out.len() as u64)
            }) else {
                return Some((-EFAULT) as u64);
            };
            // SAFETY: `slice` は検証済みで、長さはちょうど `out.len()` である。
            unsafe { copy_to_user(&slice, 0, &out) };
            Some(0)
        }
        FBIOGET_FSCREENINFO => {
            let out = fb_fix_screeninfo_bytes(&screen_fix_info(
                surface.size_bytes as u32,
                surface.stride * 4,
            ));
            // SAFETY: 同上。
            let Some(slice) = (unsafe {
                validate_user_range_for_write(page_table_root, direct_map, arg, out.len() as u64)
            }) else {
                return Some((-EFAULT) as u64);
            };
            // SAFETY: 同上。
            unsafe { copy_to_user(&slice, 0, &out) };
            Some(0)
        }
        FBIOZPRESENT => {
            // SAFETY: 同上。
            let Some(slice) = (unsafe {
                validate_user_range(page_table_root, direct_map, arg, DRM_CLIP_RECT_LEN as u64)
            }) else {
                return Some((-EFAULT) as u64);
            };
            let mut raw = [0u8; DRM_CLIP_RECT_LEN];
            // SAFETY: `slice` は検証済みで、長さはちょうど `raw.len()` である。
            if unsafe { copy_from_user(&mut raw, &slice) } != DRM_CLIP_RECT_LEN {
                return Some((-EFAULT) as u64);
            }
            let Some((x, y, width, height)) = clip_rect_area(&parse_drm_clip_rect(&raw)) else {
                return Some((-EINVAL) as u64);
            };
            // **BKL を解いてコピーする**（この関数の doc）。
            drop(bkl.take());
            crate::console::present_graphics(x, y, width, height);
            *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
            Some(0)
        }
        _ => Some((-ENOTTY) as u64),
    }
}

/// 画面の `mmap` でマップしたページの累計（`ADR-0066` の Y-c の計測）。
static SCREEN_PAGES_MAPPED: AtomicU64 = AtomicU64::new(0);

/// 画面の `mmap` でマップしたページの累計（`ADR-0066` の Y-c）。
pub fn screen_pages_mapped() -> u64 {
    SCREEN_PAGES_MAPPED.load(Ordering::Relaxed)
}

/// 画面の fd の `mmap`（`ADR-0066` の Y-c）。**バックバッファを自分の空間の `MMAP_BASE` から上へマップする。**
///
/// # 共有メモリと同じマップの仕方である
///
/// **リーフに `PTE_SHARED` の目印を立てる**（`ADR-0065`）——**`AddressSpace::detach` は目印の在るリーフを集めない**ので、
/// **プロセスが終わってもバックバッファのフレームはアロケータへ返らない。** **返すのはコンソールで、
/// 返さない**（起動時に取って、ずっと持つ）。**参照数は使わない**（Q1。カーネル常駐）。
///
/// # 新しく取らない
///
/// **リーフはバックバッファのフレームで、アロケータから取るのは中間表だけである**——**その数を破棄の会計へ
/// 足す**（共有メモリの `mmap` と同じ）。
///
/// # Safety
///
/// `direct_map` が有効であること（遠征の中で呼ぶ）。
#[inline(never)]
unsafe fn mmap_screen_from_ring3(
    len: u64,
    prot: u64,
    direct_map: DirectMap,
    allocator: &mut crate::frame_allocator::FrameAllocator,
) -> u64 {
    use crate::arch::x86_64::ActivePageTable;
    use crate::paging::permissions::PagePermissions;

    // **アロケータは呼び手（`mmap_from_ring3`）が、fd の表を読む前に借りて渡す**（2026-10-08。[`borrow_allocator`]）。
    let Some(surface) = crate::console::graphics_surface() else {
        return (-ENODEV) as u64;
    };
    const PAGE: u64 = crate::frame_allocator::FRAME_SIZE;
    let limit = surface.size_bytes.div_ceil(PAGE) * PAGE;
    if len == 0 || len > limit {
        return (-EINVAL) as u64;
    }
    let pages = len.div_ceil(PAGE);
    // **アドレスはマッピングテーブルから取る**（2026-10-06。`crate::mappings`）。
    let base = match crate::mappings::with_current(|map| {
        map.reserve(
            pages * PAGE,
            crate::mappings::MappingKind::Screen,
            prot & PROT_WRITE != 0,
            true,
        )
    }) {
        Ok(base) => base,
        Err(error) => return errno_for_map(error),
    };
    // **バックバッファは普通の RAM である**（MMIO ではない。`BackBuffer` の doc）ので、キャッシュしてよい。
    // **共有の印が付く**——**`AddressSpace::detach` が集めない**（この関数の doc）。
    let attributes = PagePermissions::user_shared(prot & PROT_WRITE != 0);
    // SAFETY: 遠征の中なので CR3 はこのプロセスの表である。
    let mut table = unsafe { ActivePageTable::current(direct_map) };
    let free_before_map = allocator.free_frame_count();
    let mut outcome = base;
    let mut mapped = 0u64;
    for page in 0..pages {
        let (Some(virt), Some(frame)) = (
            common::addr::VirtAddr::new(base + page * PAGE),
            common::addr::PhysAddr::new(surface.phys.as_u64() + page * PAGE),
        ) else {
            outcome = (-EINVAL) as u64;
            break;
        };
        // SAFETY: 稼働中のページテーブルへ、ユーザーの範囲を、バックバッファの物理ページでマップする。**バックバッファは
        // 起動時に `pages` ぶん以上を連続で取ってある**（`limit` で切った）。
        if unsafe { table.map_4kib(virt, frame, attributes, allocator) }.is_err() {
            outcome = (-ENOMEM) as u64;
            break;
        }
        SCREEN_PAGES_MAPPED.fetch_add(1, Ordering::Relaxed);
        mapped += 1;
    }
    if outcome != base {
        // SAFETY: いまマップしたバックバッファのページを、同じ稼働中のページテーブルから外す。
        unsafe { undo_shared_mapping(&mut table, base, mapped, pages * PAGE) };
    }
    let tables_taken = free_before_map.saturating_sub(allocator.free_frame_count());
    crate::userland::note_post_load_frames(tables_taken as usize);
    outcome
}

/// 1 回の `poll` に渡せる fd の数。**待ちの集合の大きさと同じである**
/// （[`crate::task::MAX_WAIT_REASONS`]。**集合に入らない数の fd を受けても待てない**）。
const MAX_POLL_FDS: usize = crate::task::MAX_WAIT_REASONS;

/// `poll` が待った回数（`ADR-0066` の Y-b の計測）。**判定「`poll` が待った」が読む。**
static POLL_WAITS: AtomicU64 = AtomicU64::new(0);

/// `poll` が待った回数（`ADR-0066` の Y-b）。
pub fn poll_waits() -> u64 {
    POLL_WAITS.load(Ordering::Relaxed)
}

/// その fd を待つときの理由（`ADR-0066` の Y-b）。**`poll` が受ける fd はこの 5 種だけである。**
///
/// **入力 fd → [`crate::task::Wait::Keyboard`]、接続 → `SocketReadable`、listener →
/// `SocketAcceptable`、パイプの読み端 → `PipeReadable`、パイプの書き端 → `PipeWritable`。** **`Wait` の種類は減らない**
/// （`ADR-0066` のステップの注）——**対応づけるだけである。**
///
/// **パイプの端は 2026-11-04 に受けた**（Wayland のクライアントは、コピーと貼り付けのパイプを待つ）。**端末は受けない**（`None` を
/// 返して `-EBADF`）。
///
/// 破壊テスト (2026-11-04, poll-refuses-pipes-test): パイプの端を受けない（直す前の形）。**確かめのイメージのパイプへの `poll` が
/// `-EBADF` で断られる。**
fn poll_reason_of(fd: u64) -> Option<crate::task::Wait> {
    crate::vfs::with_current_files(|files| {
        let file = files.get(fd as usize).ok()?;
        if file.is_input() {
            return Some(crate::task::Wait::Keyboard);
        }
        if !cfg!(feature = "poll-refuses-pipes-test") {
            if let Some(pipe) = file.pipe_read_end() {
                return Some(crate::task::Wait::PipeReadable { pipe });
            }
            if let Some(pipe) = file.pipe_write_end() {
                return Some(crate::task::Wait::PipeWritable { pipe });
            }
        }
        match file.socket_state() {
            Some(crate::vfs::SocketState::Stream { conn, side }) => {
                Some(crate::task::Wait::SocketReadable { conn, side })
            }
            Some(crate::vfs::SocketState::Listener { listener }) => {
                Some(crate::task::Wait::SocketAcceptable { listener })
            }
            _ => None,
        }
    })
}

/// [`SYS_SLEEPS_READING`] の本体（2026-10-22。`ADR-0063` の Addendum）。**その fd が読めるのを待って眠っているタスクが
/// 居れば 1、居なければ 0。** パイプの読み端か、ソケットの接続の fd だけを受ける（それ以外は `-EBADF`）。`poll` で眠る
/// タスクも、理由の集合にその fd の理由が在れば数える。
#[cfg(feature = "linux-socket-test")]
fn sleeps_reading_from_ring3(fd: u64) -> u64 {
    let reason = crate::vfs::with_current_files(|files| {
        let file = files.get(fd as usize).ok()?;
        if let Some(pipe) = file.pipe_read_end() {
            return Some(crate::task::Wait::PipeReadable { pipe });
        }
        match file.socket_state() {
            Some(crate::vfs::SocketState::Stream { conn, side }) => {
                Some(crate::task::Wait::SocketReadable { conn, side })
            }
            _ => None,
        }
    });
    match reason {
        Some(on) => u64::from(crate::task::someone_waits_on(on)),
        None => (-EBADF) as u64,
    }
}

/// その理由が今すぐ満たされていれば、`revents` に立てる印（`ADR-0066` の Y-b。0 なら満たされていない）。**覗くだけで、取らない。**
///
/// **取ってしまうと、どの理由で起きたかを返す前にイベントが消える**
/// （`crate::input::has_raw_events` の doc）。
///
/// **パイプの端は Linux の `pipe_poll` と同じ印を立てる**（2026-11-04）——読み端は、データがあれば `POLLIN`、書き手が居なければ
/// `POLLHUP`。書き端は、空きがあれば `POLLOUT`、読み手が居なければ `POLLERR`。ほかは、満たされていれば `POLLIN` だけである。
fn poll_revents_of(reason: crate::task::Wait) -> u16 {
    let bit = |on: bool, mask: u16| if on { mask } else { 0 };
    match reason {
        crate::task::Wait::Keyboard => bit(crate::input::has_raw_events(), POLLIN),
        crate::task::Wait::SocketReadable { conn, side } => {
            bit(crate::socket::readable(conn, side), POLLIN)
        }
        crate::task::Wait::SocketAcceptable { listener } => {
            bit(crate::socket::acceptable(listener), POLLIN)
        }
        crate::task::Wait::PipeReadable { pipe } => {
            let (has_data, no_writer) = crate::pipe::poll_read_end(pipe);
            bit(has_data, POLLIN) | bit(no_writer, POLLHUP)
        }
        crate::task::Wait::PipeWritable { pipe } => {
            let (room, no_reader) = crate::pipe::poll_write_end(pipe);
            bit(room, POLLOUT) | bit(no_reader, POLLERR)
        }
        // **[`poll_reason_of`] が返すのは上の 5 種だけである。** **残りは待てない。**
        _ => 0,
    }
}

/// [`SYS_POLL`] の本体（`ADR-0066` の Y-b）。**読める fd の数か `-errno` を返す。**
///
/// # 番号と配置は Linux から採る。意味は最小の部分集合である
///
/// **`ADR-0020` に従う**——**`poll`(7) と `struct pollfd`（`fd` 4＋`events` 2＋`revents` 2）を
/// そのまま採る。** **独自番号にしない**（**Linux に対応する入口が在るので、`ZEIKOS_PRIVATE_BASE`
/// は使わない**。`ADR-0066` の「番号」）。
///
/// **`ADR-0066` の Q3 は「一般の `poll` は作らない」と決めた。** **作らないのは意味の側である**
/// ——**v1 が見るのは [`POLLIN`] だけである。** **それ以外は `-EINVAL` である**（下の限界）。`timeout` は、負（無限）・0（待たない）・
/// 正（ミリ秒。切り上げたティックの締切まで待ち、過ぎたら 0）を受ける（2026-10-24。`ADR-0066` の Addendum）。
///
/// # 待つ形は W2-c からのものである
///
/// **読める者が居なければ、理由の集合で待つ**（[`crate::task::set_current_waiting_set`]）。
/// **起こされたら集合の各理由を覗き直す**——**空振りで起こしてよい**（`ADR-0061`）。
/// **BKL は解いてから譲り、起きたら取り直す**（`ADR-0036`）。
///
/// # ウィンドウは構造で閉じている
///
/// **システムコールの入口は、どちらも IF=0 で入る**（`int 0x80` は割り込みゲートが、`syscall` 命令は SFMASK が
/// IF を落とす。`crate::arch::x86_64::system_call_entry`）。**BKL を解いても IF は戻らない**
/// （`EntryInterruptGuard` は保存した RFLAGS が IF=1 のときだけ戻す。実測）——**「空だと
/// 見てから `Waiting` にする」までに合図は入らない。**
///
/// # 深い枠にコピーを置かない
///
/// **`#[inline(never)]` である**（`ADR-0063` の入口 3 つと同じ手）。**`struct pollfd` のコピーは
/// [`MAX_POLL_FDS`] 個ぶんの 32 バイトで、`dispatch` の枠には乗らない**（`ADR-0066` の Q4）。
///
/// # v1 の限界（見直すきっかけつき）
///
/// - **`events` は [`POLLIN`] だけを受ける。パイプの書き端だけは [`POLLOUT`] だけを受ける**（2026-11-04）。ほかの形は `-EINVAL`
///   （[`POLLERR`] と [`POLLHUP`] は立っていても受ける。Linux が `events` に関係なく返す印なので、2026-10-24 に受けた）。
///   **黙って無視すると、書ける待ちを頼んだ側が読める待ちで眠る。** **見直すきっかけ：ソケットの書ける待ちが要るとき。**
/// - **締切つきの頼みは、fd を [`MAX_POLL_FDS`] より 1 つ少なく受ける**（2026-10-24。集合の 1 つを締切の
///   [`crate::task::Wait::Timer`] に使う）。**見直すきっかけ：締切つきで 4 本を見張る利用者が出たとき。**
/// - **開いていない fd は `-EBADF` である**（Linux は `revents` に `POLLNVAL` を立てて
///   その 1 件だけを失敗にする）。**見直すきっかけ：混ざった集合を渡す利用者が出たとき。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn poll_from_ring3(
    fds: u64,
    nfds: u64,
    timeout: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // **`timeout` は `int` のミリ秒である**（Linux の署名）。**下位 32 ビットを符号つきで読む。** 負はどれも待ち続け、0 は待たず、
    // 正はその長さまで待つ（Linux の `poll` と同じ。2026-10-24 に正の長さを受けた。それまでは -1 と 0 だけだった）。
    let timeout = match timeout as u32 as i32 {
        ms if ms < 0 => PollTimeout::Forever,
        0 => PollTimeout::Now,
        ms => {
            let hz = u64::from(crate::machine::pc::timer_frequency_hz());
            let ms = i64::from(ms);
            // 範囲の内なので失敗しない（秒は正、ナノ秒は 10 億未満）。
            let ticks = common::time::ticks_for_duration(ms / 1000, (ms % 1000) * 1_000_000, hz)
                .unwrap_or(0);
            PollTimeout::Until(crate::arch::x86_64::monotonic_ticks().saturating_add(ticks))
        }
    };
    // SAFETY: 呼び出し元契約をそのまま渡す。`bkl` はいま保持しているガードである。
    unsafe { poll_with_timeout(fds, nfds, timeout, page_table_root, direct_map, bkl) }
}

/// `poll`・`ppoll` が待つ長さ（2026-10-24）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollTimeout {
    /// 読めるまで待つ（`poll` の -1、`ppoll` の NULL）。
    Forever,
    /// 待たない（`poll` の 0、`ppoll` の 0 秒 0 ナノ秒）。
    Now,
    /// 単調なティックがこの値に届くまで待つ（`poll` と `ppoll` の正の長さ）。**待ちの集合の 1 つを締切（[`crate::task::Wait::Timer`]）に
    /// 使うので、見られる fd は [`MAX_POLL_FDS`] より 1 つ少ない。**
    Until(u64),
}

/// `poll`・`ppoll` の共通の本体（2026-10-24 に [`poll_from_ring3`] から分けた）。確かめと待ち方は [`poll_from_ring3`] の doc の
/// とおりで、待つ長さだけを `timeout` で受ける。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn poll_with_timeout(
    fds: u64,
    nfds: u64,
    timeout: PollTimeout,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // 締切つきなら、集合の 1 つを締切に使う。
    let fd_limit = match timeout {
        PollTimeout::Until(_) => MAX_POLL_FDS - 1,
        _ => MAX_POLL_FDS,
    };
    if nfds == 0 || nfds > fd_limit as u64 {
        return (-EINVAL) as u64;
    }
    let count = nfds as usize;
    let bytes = (count * POLLFD_LEN) as u64;
    // **踏み込む前に検証する。**
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) =
        (unsafe { validate_user_range_for_write(page_table_root, direct_map, fds, bytes) })
    else {
        return (-EFAULT) as u64;
    };
    let mut raw = [0u8; MAX_POLL_FDS * POLLFD_LEN];
    // SAFETY: `slice` は検証済みで、長さはちょうど `bytes` である。
    let read = unsafe { copy_from_user(&mut raw[..count * POLLFD_LEN], slice.as_readable()) };
    if read != count * POLLFD_LEN {
        return (-EFAULT) as u64;
    }
    // **欄を割るのは abi の `parse_pollfd` で、受けるかどうかを決めて待つ理由へ対応づけるのはここである**
    // （`ADR-0071` の決定 1 の 2 で分けた。2026-09-30）。
    // 書き戻すときに確かめ直すので、ユーザーのアドレスを取っておく（下の `fds` が名前を隠す）。
    let fds_at = fds;
    let (fds, _) = raw.as_chunks::<POLLFD_LEN>();
    let mut reasons = [None; MAX_POLL_FDS];
    let mut invalid = [false; MAX_POLL_FDS];
    for (index, slot) in reasons.iter_mut().enumerate().take(count) {
        let request = parse_pollfd(&fds[index]);
        // **負の fd は見ない**（Linux と同じ。`revents` は 0 のまま）。
        if request.fd < 0 {
            continue;
        }
        // **`events` が 0 の欄は、開いているかの問い合わせである**（2026-10-06。Rust の `std` が起動時に 0・1・2 へ打つ）。
        // 開いていなければ `POLLNVAL` を返し、開いていれば何も起きない（Linux と同じ）。
        if request.events == 0 {
            let open =
                crate::vfs::with_current_files(|files| files.get(request.fd as usize).is_ok());
            if !open {
                invalid[index] = true;
            }
            continue;
        }
        // **`POLLERR` と `POLLHUP` は、`events` に立っていても受ける**（2026-10-24）。Linux はこの 2 つを `events` に関係なく
        // 返すので、頼んでも意味は変わらない。wayland-client は `POLLIN | POLLERR` で待つ。
        let wanted = request.events & !(POLLERR | POLLHUP);
        if wanted != POLLIN && wanted != POLLOUT {
            return (-EINVAL) as u64;
        }
        let Some(reason) = poll_reason_of(request.fd as u64) else {
            return (-EBADF) as u64;
        };
        // **パイプの書き端は `POLLOUT` で、ほかは `POLLIN` で待つ**（2026-11-04）。
        let writable_end = matches!(reason, crate::task::Wait::PipeWritable { .. });
        if writable_end != (wanted == POLLOUT) {
            return (-EINVAL) as u64;
        }
        *slot = Some(reason);
    }
    loop {
        // **読める者を数え、`revents` を組む。**
        let mut ready = 0usize;
        let mut revents = [0u16; MAX_POLL_FDS];
        for (index, slot) in reasons.iter().enumerate().take(count) {
            if invalid[index] {
                revents[index] = POLLNVAL;
                ready += 1;
                continue;
            }
            let Some(reason) = *slot else {
                continue;
            };
            let bits = poll_revents_of(reason);
            if bits == 0 {
                continue;
            }
            // 破壊テスト (Y-b, poll-mistakes-the-member): 隣の欄へ目印を付ける。**待ちも起こしも
            // 正しいままで、「どの fd が読めるか」だけが入れ替わる**——**判定「listener で
            // 起きた」「ソケットで起きた」が落ちる。**
            let at = if cfg!(feature = "poll-mistakes-the-member") {
                (index + 1) % count
            } else {
                index
            };
            revents[at] = bits;
            ready += 1;
        }
        if ready > 0 {
            let (fds, _) = raw.as_chunks_mut::<POLLFD_LEN>();
            for (index, revent) in revents.iter().enumerate().take(count) {
                set_pollfd_revents(&mut fds[index], *revent);
            }
            // **`revents` を組んでから、書き戻す先を確かめ直す**（2026-10-22）。上で確かめた範囲は、眠っている間（BKL を
            // 放している間）に同じプロセスの別のスレッドが `munmap`・`mprotect` しうる。確かめと書きの間は BKL を放さない。
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            let Some(slice) = (unsafe {
                validate_user_range_for_write(page_table_root, direct_map, fds_at, bytes)
            }) else {
                return (-EFAULT) as u64;
            };
            // SAFETY: `slice` はいま確かめた範囲で、確かめてから BKL を放していない。書く長さは `bytes` を越えない。
            unsafe { copy_to_user(&slice, 0, &raw[..count * POLLFD_LEN]) };
            return ready as u64;
        }
        // **待たない頼み（`timeout` = 0）と、締切を過ぎた待ちは、ここで 0 を返す。**
        match timeout {
            PollTimeout::Now => return 0,
            PollTimeout::Until(deadline) if crate::arch::x86_64::monotonic_ticks() >= deadline => {
                return 0
            }
            _ => {}
        }
        // **キーボードを待つ集合は、待つ条件が端末の `read(0)` と同じである**（`sys_read` の端末分岐の doc）。
        // **対話の口が据えられていない間と、スクリプトが入力を駆動している間は待たない**
        // ——**起動シーケンスとスクリプトのグループが止まらないようにするためである。**
        // **呼ぶ側は `-EAGAIN` を回して待つ**（`polld` と `inputd` の形）。
        //
        // **キーボードを含まない集合（ソケットと listener だけ）は、この条件に関係なく待つ**（2026-10-22。`ADR-0063` の
        // Addendum）。ソケットの `read` が前景に関係なく待つのと同じで、Linux の `poll(timeout = -1)` も `-EAGAIN` を返さない。
        // 待つ理由が 1 つも無い集合（負の fd と開いているかの問い合わせだけ）は、これまでどおり待たない。
        let waits_on_keyboard = reasons
            .iter()
            .take(count)
            .any(|slot| matches!(slot, Some(crate::task::Wait::Keyboard)));
        // 締切つきなら、fd に待つ理由が無くても締切まで待つ（Linux の `ppoll` と同じ）。
        let nothing_to_wait_on = reasons.iter().take(count).all(Option::is_none)
            && !matches!(timeout, PollTimeout::Until(_));
        if (waits_on_keyboard || nothing_to_wait_on)
            && (!crate::console::foreground_installed() || crate::input::script_drives_input())
        {
            return (-EAGAIN) as u64;
        }
        // **理由の集合を組む。**
        let mut set = crate::task::WaitSet::empty();
        for slot in reasons.iter().take(count) {
            // 破壊テスト (Y-b, poll-waits-on-one-member): 集合へ入れるのは最初の 1 本だけにする。
            // **落ちた合図では誰も起こさないので `polld` が戻らない**——**判定「集合に 2 本
            // 入った」が落ち、戻らないので計測の行も出ない**（`ADR-0066` の Y-b の表）。
            if cfg!(feature = "poll-waits-on-one-member") && !set.is_empty() {
                break;
            }
            let Some(reason) = *slot else {
                continue;
            };
            if !set.push(reason) {
                // **集合に入らない**——**[`MAX_POLL_FDS`] で断っているので、ここへは来ない。**
                return (-EINVAL) as u64;
            }
        }
        // **締切を集合へ入れる**（2026-10-24。ティックの `wake_expired_timers` が起こす。`epoll_wait` と同じ形）。締切つきの
        // 頼みは fd を 1 つ少なく受けているので、入らないことは無い。
        if let PollTimeout::Until(deadline) = timeout {
            if !set.push(crate::task::Wait::Timer { deadline }) {
                return (-EINVAL) as u64;
            }
        }
        // 破壊テスト (Y-b, poll-never-waits): 待たずに 0 を返す。**呼ぶ側が回して待つ形へ戻る**
        // ——**判定「`poll` が待った」だけが落ちる。** **`cfg!` で書くのは、`#[cfg]` の早い
        // 戻りにすると「回らない回し」になって `clippy` が止めるためである。**
        if cfg!(feature = "poll-never-waits") {
            return 0;
        }
        POLL_WAITS.fetch_add(1, Ordering::Relaxed);
        if sleep_released(set, bkl) == Woke::ProcessEnded {
            return (-EINTR) as u64;
        }
    }
}

/// `ppoll` の `sigsetsize` に受ける値（Linux の `sizeof(sigset_t)`。x86_64 では 8 バイト）。
const PPOLL_SIGSET_LEN: u64 = 8;

/// [`SYS_PPOLL`] の本体（2026-10-24）。`ppoll(fds, nfds, tsp, sigmask, sigsetsize)`。**読める fd の数か `-errno` を返す。**
///
/// # 確かめる順は Linux と同じ（`fs/select.c` の `ppoll`）
///
/// 1. `tsp` が NULL でなければ `struct timespec` を読む。読めなければ `-EFAULT`、秒が負かナノ秒が 0 未満か 10 億以上なら
///    `-EINVAL`。0 秒 0 ナノ秒なら待たない。NULL なら読めるまで待つ。
/// 2. `sigmask` が NULL でなければ、`sigsetsize` が 8 でなければ `-EINVAL`、8 バイトが読めなければ `-EFAULT`。NULL なら
///    `sigsetsize` を見ない。
/// 3. `fds` と `nfds` を `poll` と同じに見て、待つ（[`poll_with_timeout`]。fd の種類の受け方・キーボードを含む集合の扱いも
///    `poll` と同じ）。
/// 4. `tsp` が NULL でなく、長さが 0 でなければ、残りの長さを `tsp` へ書き戻す（Linux と同じ）。書く直前に確かめ、書けなければ
///    書かずに 3 の答えを返す（Linux も、書き戻しの失敗では答えを変えない）。
///
/// # Linux との差（`ADR-0066` の 2026-10-24 の Addendum）
///
/// - **`sigmask` は確かめるだけで、待つ間のマスクにしない。** ZeikOS は、待っている間にシグナルを届けない。マスクを
///   入れ替えても見える違いが無いので、入れ替えない。
/// - **締切つきの頼みは、fd を [`MAX_POLL_FDS`] より 1 つ少なく受ける**（集合の 1 つを締切に使う）。`nfds` が 0 の頼みは、
///   `poll` と同じく `-EINVAL` である（Linux は締切まで眠る）。
/// - 残りの長さは、ティック（10 ミリ秒）の単位である。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn ppoll_from_ring3(
    args: &[u64; 6],
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    let [fds, nfds, tsp, sigmask, sigsetsize, _] = *args;
    let hz = u64::from(crate::machine::pc::timer_frequency_hz());
    // 1. 待つ長さ。
    let timeout = if tsp == 0 {
        PollTimeout::Forever
    } else {
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        let Some(slice) =
            (unsafe { validate_user_range(page_table_root, direct_map, tsp, TIMESPEC_LEN as u64) })
        else {
            return (-EFAULT) as u64;
        };
        let mut raw = [0u8; TIMESPEC_LEN];
        // SAFETY: slice は検証済みで、長さは TIMESPEC_LEN ちょうどである。
        if unsafe { copy_from_user(&mut raw, &slice) } != TIMESPEC_LEN {
            return (-EFAULT) as u64;
        }
        let request = parse_timespec(&raw);
        let Ok(ticks) = common::time::ticks_for_duration(request.sec, request.nsec, hz) else {
            return (-EINVAL) as u64;
        };
        if request.sec == 0 && request.nsec == 0 {
            PollTimeout::Now
        } else {
            PollTimeout::Until(crate::arch::x86_64::monotonic_ticks().saturating_add(ticks))
        }
    };
    // 2. シグナルのマスク（確かめるだけ。doc の「Linux との差」）。
    if sigmask != 0 {
        if sigsetsize != PPOLL_SIGSET_LEN {
            return (-EINVAL) as u64;
        }
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        let Some(slice) = (unsafe {
            validate_user_range(page_table_root, direct_map, sigmask, PPOLL_SIGSET_LEN)
        }) else {
            return (-EFAULT) as u64;
        };
        let mut raw = [0u8; PPOLL_SIGSET_LEN as usize];
        // SAFETY: slice は検証済みで、長さは 8 バイトちょうどである。
        if unsafe { copy_from_user(&mut raw, &slice) } != raw.len() {
            return (-EFAULT) as u64;
        }
    }
    // 3. 待つ。
    // SAFETY: 呼び出し元契約をそのまま渡す。`bkl` はいま保持しているガードである。
    let answer = unsafe { poll_with_timeout(fds, nfds, timeout, page_table_root, direct_map, bkl) };
    // 4. 残りの長さを書き戻す。**書く直前に確かめる**——待つ間に別のスレッドが `tsp` の範囲を外しうる。
    if let PollTimeout::Until(deadline) = timeout {
        let left = deadline.saturating_sub(crate::arch::x86_64::monotonic_ticks());
        let (sec, nsec) = common::time::timespec_from_ticks(left, hz);
        let bytes = timespec_bytes(&Timespec {
            sec: sec as i64,
            nsec: nsec as i64,
        });
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        if let Some(slice) = unsafe {
            validate_user_range_for_write(page_table_root, direct_map, tsp, TIMESPEC_LEN as u64)
        } {
            // 書いた長さ（返り値）は、わざと見ない。書き戻しの成否で答えを変えないのは Linux と同じである（`poll_select_finish`）。
            // SAFETY: `slice` はいま確かめた範囲で、確かめてから BKL を放していない。書く長さは TIMESPEC_LEN ちょうどである。
            unsafe { copy_to_user(&slice, 0, &bytes) };
        }
    }
    answer
}

/// [`SYS_BIND`] の本体。**名前を取り、fd を listener にする**（`listen` はまだ）。
///
/// **名前はカーネルの表に置く**——**ファイルシステムに inode は
/// 作らない。** **抽象名（先頭 NUL）は `-EINVAL`。**
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn bind_from_ring3(
    fd: u64,
    addr: u64,
    addrlen: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    match socket_state_of(fd) {
        Ok(crate::vfs::SocketState::Unbound) => {}
        Ok(_) => return (-EINVAL) as u64,
        Err(errno) => return errno,
    }
    let mut name = [0u8; crate::socket::NAME_MAX];
    // SAFETY: 呼び出し元契約による。
    let len =
        match unsafe { read_socket_name(addr, addrlen, page_table_root, direct_map, &mut name) } {
            Ok(len) => len,
            Err(errno) => return (-errno) as u64,
        };
    match crate::socket::bind(&name[..len]) {
        Ok(listener) => {
            let set = crate::vfs::with_current_files(|files| {
                files.set_socket_state(fd as usize, crate::vfs::SocketState::Listener { listener })
            });
            // 上の `socket_state_of` から BKL を放していない（この関数はガードを受けない）ので、別のスレッドが fd を差し替える間は無い。
            debug_assert!(
                set,
                "bind: fd {fd} stopped being a socket while the BKL was held"
            );
            0
        }
        Err(crate::socket::BindError::NameTaken) => (-EADDRINUSE) as u64,
        Err(crate::socket::BindError::NoRoom) => (-ENOBUFS) as u64,
    }
}

/// [`SYS_LISTEN`] の本体。**`bind` 済みの fd だけを受ける。** **`backlog` は見ない**
/// （接続の上限で頭を切る。Linux の `somaxconn` と同じ形）。
#[inline(never)]
fn listen_from_ring3(fd: u64, _backlog: u64) -> u64 {
    match socket_state_of(fd) {
        Ok(crate::vfs::SocketState::Listener { listener }) => {
            if crate::socket::listen(listener) {
                0
            } else {
                (-EINVAL) as u64
            }
        }
        Ok(_) => (-EINVAL) as u64,
        Err(errno) => errno,
    }
}

/// [`SYS_ACCEPT`] の本体。**待ち行列が空なら待つ**（[`crate::task::Wait::SocketAcceptable`]）。
/// **繋がった接続を新しい fd に置く。**
///
/// **`addr` が NULL でなければ、相手の名前として `AF_UNIX` の空の名前を書き、`*addrlen` を 2 にする**（Linux が
/// 名前の無い相手に返す形。`ADR-0087`。それまでは `-EINVAL` だった——`ADR-0064` の限界 3）。**`accept4` の `flags` は
/// `SOCK_CLOEXEC` と `SOCK_NONBLOCK` を受ける**（前者は fd の `FD_CLOEXEC` の印に持つ（2026-10-20。`exec` が無いので効き目は無い））。
///
/// # 待たない印（2026-10-19）
///
/// - **listener に印が立っていれば、待ち行列が空のとき `-EAGAIN` を返す**（wayland-server は、これを「もう無い」の
///   意味に使う）。
/// - **受けた fd の印は、`accept4` の `SOCK_NONBLOCK` だけで決まる。** listener の印は引き継がない（Linux と同じ。
///   `accept` で受けた fd は待つ）。
///
/// # 確かめる順と、fd の表の空き（2026-11-03。`ADR-0091` の Addendum）
///
/// **Linux の `__sys_accept4` と同じ順に見る**——fd が開いていなければ `-EBADF`、`flags` に知らないビットがあれば
/// `-EINVAL`、fd の表に空きが無ければ `-EMFILE`、ソケットでなければ `-ENOTSOCK`、listener でなければ `-EINVAL`。
/// **空きは待ち行列から取る前に見る**ので、`-EMFILE` のとき接続は待ち行列に残り、1 つ空ければ次の `accept` で受けられる。
/// **待って起きた後にも見直す**——眠っている間に、同じプロセスの別のスレッドが表を埋めうる（Linux は待つ前に番号を
/// 取っておくので、この形では埋めた側が `-EMFILE` を受ける。こちらは `accept` の側が受ける）。
///
/// 破壊テスト (`ADR-0064`, socket-accept-does-not-wait): 待たずに `-EAGAIN` を返す。
/// **`sockd` が `accept failed` で終わる。**
///
/// 破壊テスト (2026-11-03, accept-takes-before-checking-test): 空きを見ずに待ち行列から取る（直す前の形）。**取った接続は
/// 表に置けずに閉じられ、`wl-fd-limit-rust` の 1 つ空けた後の `accept` が `-EAGAIN` で断られる。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。`bkl` は今持っているガードであること。
#[inline(never)]
unsafe fn accept_from_ring3(
    fd: u64,
    addr: u64,
    addrlen: u64,
    flags: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if let Err(error) = crate::vfs::with_current_files(|files| files.get(fd as usize).map(|_| ())) {
        return (-errno_for_file_table(error)) as u64;
    }
    if flags & !(SOCK_CLOEXEC | SOCK_NONBLOCK) != 0 {
        return (-EINVAL) as u64;
    }
    if !accept_has_free_slot() {
        return (-EMFILE) as u64;
    }
    let listener = match socket_state_of(fd) {
        Ok(crate::vfs::SocketState::Listener { listener }) => listener,
        Ok(_) => return (-EINVAL) as u64,
        Err(errno) => return errno,
    };
    let listener_nonblocking = socket_nonblocking_of(fd);
    if addr != 0 {
        // **書けることを先に見る**（取った接続を戻せないため）。`addrlen` は `socklen_t`（4 バイト）。
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        let Some(bytes) = (unsafe { read_user_fixed::<4>(page_table_root, direct_map, addrlen) })
        else {
            return (-EFAULT) as u64;
        };
        let room = u64::from(u32::from_le_bytes(bytes)).min(2);
        // SAFETY: 同上。書く前に、書けるアドレスかを見るだけである。
        let writable = unsafe {
            validate_user_range_for_write(page_table_root, direct_map, addr, room).is_some()
                && validate_user_range_for_write(page_table_root, direct_map, addrlen, 4).is_some()
        };
        if !writable {
            return (-EFAULT) as u64;
        }
    }
    loop {
        match crate::socket::accept(listener) {
            crate::socket::AcceptOutcome::Connection(conn) => {
                if addr != 0 {
                    let family = (AF_UNIX as u16).to_le_bytes();
                    // SAFETY: 上で書けることを見たアドレスである。
                    let bytes =
                        unsafe { read_user_fixed::<4>(page_table_root, direct_map, addrlen) }
                            .unwrap_or([0; 4]);
                    let room = (u32::from_le_bytes(bytes) as usize).min(2);
                    // SAFETY: 同上。
                    let written = unsafe {
                        write_user_fixed(page_table_root, direct_map, addr, &family[..room])
                            && write_user_fixed(
                                page_table_root,
                                direct_map,
                                addrlen,
                                &2u32.to_le_bytes(),
                            )
                    };
                    if !written {
                        crate::socket::close_end(conn, crate::socket::Side::Server);
                        return (-EFAULT) as u64;
                    }
                }
                // **空きは上で見たので、置けないことは無い**（見てからここまで BKL を持ち続けている）。置けなければ、
                // 取った接続の server 側を閉じる——相手は EOF を見る。
                let inserted = crate::vfs::with_current_files(|files| {
                    files.insert_with_cloexec(
                        crate::vfs::File::Socket {
                            state: crate::vfs::SocketState::Stream {
                                conn,
                                side: crate::socket::Side::Server,
                            },
                            // **listener の印は引き継がない**（Linux と同じ。上の doc）。
                            nonblocking: flags & SOCK_NONBLOCK != 0,
                        },
                        flags & SOCK_CLOEXEC != 0,
                    )
                });
                return match inserted {
                    Ok(new_fd) => new_fd as u64,
                    Err(error) => {
                        crate::socket::close_end(conn, crate::socket::Side::Server);
                        (-errno_for_file_table(error)) as u64
                    }
                };
            }
            crate::socket::AcceptOutcome::NoListener => return (-EINVAL) as u64,
            crate::socket::AcceptOutcome::Empty => {
                // **印が立っていれば待たない**（2026-10-19）。
                // 破壊テスト (2026-10-19, socket-ignores-nonblocking-test): listener の印を見ずに待つ。**待たない listener の
                // `accept` が、後から繋がった接続を待って受ける。**
                if listener_nonblocking && !cfg!(feature = "socket-ignores-nonblocking-test") {
                    return (-EAGAIN) as u64;
                }
                #[cfg(feature = "socket-accept-does-not-wait")]
                return (-EAGAIN) as u64;
                #[cfg(not(feature = "socket-accept-does-not-wait"))]
                {
                    crate::socket::note_accept_wait();
                    if sleep_released(
                        crate::task::WaitSet::single(crate::task::Wait::SocketAcceptable {
                            listener,
                        }),
                        bkl,
                    ) == Woke::ProcessEnded
                    {
                        return (-EINTR) as u64;
                    }
                    // **眠っている間に表が埋まったら、取らずに断る**（上の doc の「確かめる順」）。
                    if !accept_has_free_slot() {
                        return (-EMFILE) as u64;
                    }
                }
            }
        }
    }
}

/// `accept4` が待ち行列から取る前に、今のプロセスの fd の表に空きが在るか（2026-11-03）。
///
/// 破壊テスト (2026-11-03, accept-takes-before-checking-test): 常に真を返す（直す前の形。[`accept_from_ring3`] の doc）。
fn accept_has_free_slot() -> bool {
    cfg!(feature = "accept-takes-before-checking-test")
        || crate::vfs::with_current_files(|files| files.has_free_slot())
}

/// `open` が作る・切る前に見る、fd の表の空き（2026-11-30。`ADR-0091` の Addendum）。
///
/// 破壊テスト (2026-11-30, open-creates-before-checking-test): 空きを見ない（直す前の形）。満杯の表へ `O_TRUNC` で開くと
/// 中身が消え、`O_CREAT` で開くと無かったファイルが残ってから `-EMFILE` が返る。
fn open_has_free_slot() -> bool {
    cfg!(feature = "open-creates-before-checking-test")
        || crate::vfs::with_current_files(|files| files.has_free_slot())
}

/// [`SYS_CONNECT`] の本体。**名前で繋ぎ、fd をその場でストリームにする。**
///
/// **待ち受けが無ければ `-ECONNREFUSED`、待ち行列が満杯なら `-EAGAIN`。**
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn connect_from_ring3(
    fd: u64,
    addr: u64,
    addrlen: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    match socket_state_of(fd) {
        Ok(crate::vfs::SocketState::Unbound) => {}
        Ok(crate::vfs::SocketState::Stream { .. }) => return (-EISCONN) as u64,
        Ok(crate::vfs::SocketState::Listener { .. }) => return (-EINVAL) as u64,
        Err(errno) => return errno,
    }
    let mut name = [0u8; crate::socket::NAME_MAX];
    // SAFETY: 呼び出し元契約による。
    let len =
        match unsafe { read_socket_name(addr, addrlen, page_table_root, direct_map, &mut name) } {
            Ok(len) => len,
            Err(errno) => return (-errno) as u64,
        };
    match crate::socket::connect(&name[..len]) {
        Ok(conn) => {
            let set = crate::vfs::with_current_files(|files| {
                files.set_socket_state(
                    fd as usize,
                    crate::vfs::SocketState::Stream {
                        conn,
                        side: crate::socket::Side::Client,
                    },
                )
            });
            // 上の `socket_state_of` から BKL を放していない（この関数はガードを受けない）ので、別のスレッドが fd を差し替える間は無い。
            debug_assert!(
                set,
                "connect: fd {fd} stopped being a socket while the BKL was held"
            );
            0
        }
        Err(crate::socket::ConnectError::NoListener) => (-ECONNREFUSED) as u64,
        Err(crate::socket::ConnectError::NoRoom) => (-EAGAIN) as u64,
    }
}

/// ソケットのストリームから読む（`ADR-0064`）。**空なら待つ。相手が閉じていれば 0（EOF）。**
///
/// **`wait` が偽なら、空のとき待たずに `-EAGAIN` を返す**（2026-10-19。待たない印か `MSG_DONTWAIT`。
/// [`socket_call_waits`]）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn read_from_socket(
    end: StreamEnd,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    let StreamEnd { conn, side, wait } = end;
    if count == 0 {
        return 0;
    }
    let want = count.min(crate::socket::SOCKET_RING as u64);
    let mut kbuf = [0u8; crate::socket::SOCKET_RING];
    loop {
        // **書き先は、取り出す直前に、毎回確かめる**（2026-10-22。`read_eventfd` と同じ形）。待つ前に確かめた範囲は、
        // 眠っている間（BKL を放している間）に同じプロセスの別のスレッドが `munmap`・`mprotect` しうる。**確かめ・
        // 取り出し・書きの間は BKL を放さない**ので、この 3 つの間に範囲は変わらない。書けなければ、取らずに `-EFAULT`。
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        let Some(slice) =
            (unsafe { validate_user_range_for_write(page_table_root, direct_map, buf, want) })
        else {
            return (-EFAULT) as u64;
        };
        match crate::socket::read_into(conn, side, &mut kbuf[..want as usize]) {
            crate::socket::ReadOutcome::Bytes(got) => {
                // SAFETY: `slice` はいま確かめた範囲で、確かめてから BKL を放していない。`got` はその長さを越えない。
                let written = unsafe { copy_to_user(&slice, 0, &kbuf[..got]) };
                return written as u64;
            }
            crate::socket::ReadOutcome::Eof => return 0,
            crate::socket::ReadOutcome::NoConnection => return (-ENOTCONN) as u64,
            crate::socket::ReadOutcome::Empty => {
                if !wait {
                    return (-EAGAIN) as u64;
                }
                crate::socket::note_reader_wait();
                if sleep_released(
                    crate::task::WaitSet::single(crate::task::Wait::SocketReadable { conn, side }),
                    bkl,
                ) == Woke::ProcessEnded
                {
                    return (-EINTR) as u64;
                }
            }
        }
    }
}

/// ソケットのその側が読める（データか EOF）か、接続が無くなるまで待つ（2026-09-23）。
///
/// **読みはしない**——**続く [`read_from_socket`] が読む。** **待ち方は [`read_from_socket`] と同じで、
/// 待ちの数も同じ計測へ数える。** **接続が無ければ待たない**（続く読みが `-ENOTCONN` を返す）。**プロセスの終わりの印で
/// 戻ったら [`Woke::ProcessEnded`] を返す**（呼び手は `-EINTR` を返す）。
#[cfg_attr(feature = "socket-recvmsg-takes-fd-first", allow(dead_code))]
fn wait_until_readable(
    conn: u8,
    side: crate::socket::Side,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> Woke {
    while !crate::socket::readable_or_gone(conn, side) {
        crate::socket::note_reader_wait();
        if sleep_released(
            crate::task::WaitSet::single(crate::task::Wait::SocketReadable { conn, side }),
            bkl,
        ) == Woke::ProcessEnded
        {
            return Woke::ProcessEnded;
        }
    }
    Woke::Woken
}

/// ソケットのストリームへ書く（`ADR-0064`）。**満杯なら待つ。相手が閉じていれば `-EPIPE`。**
///
/// **部分書きである**——**入った数を返す。** **`userlib::write_all` が残りを回す。**
///
/// **`wait` が偽なら、満杯のとき待たずに `-EAGAIN` を返す**（2026-10-19。少しでも空きがあれば、入った数を返すのは
/// 待つときと同じである。[`socket_call_waits`]）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn write_to_socket(
    end: StreamEnd,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    let StreamEnd { conn, side, wait } = end;
    if count == 0 {
        return 0;
    }
    let want = count.min(crate::socket::SOCKET_RING as u64);
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) = (unsafe { validate_user_range(page_table_root, direct_map, buf, want) })
    else {
        return (-EFAULT) as u64;
    };
    let mut kbuf = [0u8; crate::socket::SOCKET_RING];
    // SAFETY: `slice` は検証済みで、`want` はその長さである。
    let read = unsafe { copy_from_user(&mut kbuf[..want as usize], &slice) };
    if read == 0 {
        return (-EFAULT) as u64;
    }
    loop {
        match crate::socket::write_from(conn, side, &kbuf[..read]) {
            crate::socket::WriteOutcome::Bytes(put) => return put as u64,
            crate::socket::WriteOutcome::PeerClosed => return (-EPIPE) as u64,
            crate::socket::WriteOutcome::NoConnection => return (-ENOTCONN) as u64,
            crate::socket::WriteOutcome::Full => {
                if !wait {
                    return (-EAGAIN) as u64;
                }
                crate::socket::note_writer_wait();
                if sleep_released(
                    crate::task::WaitSet::single(crate::task::Wait::SocketWritable { conn, side }),
                    bkl,
                ) == Woke::ProcessEnded
                {
                    return (-EINTR) as u64;
                }
            }
        }
    }
}

/// `mmap` がマップする基点（プロセスごと）。**イメージ・ヒープ・スタックは `0x400000..0x800000` に
/// 収まっているので、その上（PML4\[0\] の空き）へ順にマップする**（`ADR-0065`。ウィンドウの拡張は要らない）。
///
/// **配るアドレスは、プロセスごとのマッピングテーブルが決める**（`crate::mappings`。2026-10-06。ここから上へ、空いている所を
/// first-fit で探す）。**2026-10-03 から 10-06 までは、プロセスごとの `Heap` が次のアドレスを 1 つ持っていた**（上へ進む
/// だけで、返した範囲を覚えない）。**それより前はスロットごとの `static` だった**——親と、親が起動した子と、続けて
/// 走るプロセスが同じスロットを使うので、どのプロセスも `MMAP_BASE` から始まらなかった（実測: 起動時の
/// `syscall-test` が 1 ページ使った後、シェルの子の最初の `mmap` は `0x10001000`、次の子は `0x10003000` から始まった）。
pub(crate) const MMAP_BASE: u64 = 0x1000_0000;

/// [`crate::mappings::MapError`] を errno へコピーする。
fn errno_for_map(error: crate::mappings::MapError) -> u64 {
    use crate::mappings::MapError;
    match error {
        MapError::NotActive | MapError::NoRoom | MapError::TableFull => (-ENOMEM) as u64,
        MapError::BadRange
        | MapError::PartOfAMapping
        | MapError::NotRemovable
        | MapError::NotGrowable => (-EINVAL) as u64,
        MapError::Overlap => (-EEXIST) as u64,
        // Linux の `mprotect` は、範囲にマップしていない所が在れば `-ENOMEM` を返す。
        MapError::NotMapped => (-ENOMEM) as u64,
    }
}

/// 無名の `mmap`（2026-10-06。`ADR-0082`）。**ゼロで埋めたフレームを、その場でマップする**（遅延はしない。musl の起動が取るのは
/// 4 KiB から 16 KiB が数個で、遅延の価値が無い。大きい要求の上限は [`ANONYMOUS_MMAP_MAX`]）。
///
/// - `len` は 0 でなく、ページへ切り上げる。`PROT_EXEC` は `-EPERM`（W^X。無名のマッピングを実行させない）。
/// - `PROT_NONE` は、範囲だけ取って何もマップしない（触ればページフォルトになる。Linux と同じ）。
/// - 取ったフレームは、空間ごとの会計（`brk` と同じ `note_taken` / `note_post_load_frames`）に足す。
///   途中で取れなくなったら、マップした分を外して返し、`-ENOMEM`。
///
/// # Safety
///
/// 呼び出し元契約により `direct_map` は有効で、遠征の中なので CR3 はこのプロセスのもの。
#[inline(never)]
unsafe fn mmap_anonymous_from_ring3(
    fixed: Option<(u64, FixedPlacement)>,
    len: u64,
    prot: u64,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    use crate::arch::x86_64::ActivePageTable;
    use crate::mappings::{MappingKind, PAGE_SIZE};
    use crate::paging::permissions::PagePermissions;

    if len == 0 || len > ANONYMOUS_MMAP_MAX {
        return (-if len == 0 { EINVAL } else { ENOMEM }) as u64;
    }
    if prot & PROT_EXEC != 0 {
        return (-EPERM) as u64;
    }
    let bytes = len.div_ceil(PAGE_SIZE) * PAGE_SIZE;
    let writable = prot & PROT_WRITE != 0;
    let present = prot & (PROT_READ | PROT_WRITE) != 0;
    if let Some((addr, _)) = fixed {
        // **アドレスを指定する形**（2026-10-06）。ページの境界に在ること。**ユーザーの範囲に収まること**（2026-10-07。
        // 下限より下は `-EPERM`、上限を越えれば `-ENOMEM`。Linux の `mmap_min_addr` と `TASK_SIZE_MAX` と同じ答え）。
        if !addr.is_multiple_of(PAGE_SIZE) || addr == 0 {
            return (-EINVAL) as u64;
        }
        if addr < USER_MAPPING_MIN {
            return (-EPERM) as u64;
        }
        if exceeds_user_limit(addr, bytes) {
            return (-ENOMEM) as u64;
        }
    }
    // **引数だけの確かめの直後に借りる**（2026-10-08。[`borrow_allocator`]）。ここから下はマッピングテーブルを読むので、
    // 借りて（眠ったなら起きて）から読む。`MAP_FIXED` の置き換えも、マップするのも、この 1 回の貸し出しで行う。
    let Some(mut loan) = borrow_allocator(bkl) else {
        return (-ENOMEM) as u64;
    };
    let allocator: &mut crate::frame_allocator::FrameAllocator = &mut loan;
    let base = match fixed {
        None => match crate::mappings::with_current(|map| {
            map.reserve(bytes, MappingKind::Anonymous, writable, present)
        }) {
            Ok(base) => base,
            Err(error) => return errno_for_map(error),
        },
        Some((addr, how)) => {
            let placed = match how {
                // SAFETY: 呼び出し元契約をそのまま渡す。
                FixedPlacement::Replace => unsafe {
                    replace_range_for_fixed(addr, bytes, direct_map, allocator)
                },
                FixedPlacement::OnlyIfFree => {
                    if crate::mappings::with_current(|map| map.overlaps_any(addr, bytes)) {
                        Err(crate::mappings::MapError::Overlap)
                    } else {
                        Ok(())
                    }
                }
            };
            if let Err(error) = placed {
                return errno_for_map(error);
            }
            if let Err(error) = crate::mappings::with_current(|map| {
                map.register(
                    addr,
                    addr + bytes,
                    MappingKind::Anonymous,
                    writable,
                    present,
                )
            }) {
                return errno_for_map(error);
            }
            addr
        }
    };
    if !present {
        return base;
    }
    // SAFETY: 遠征の中なので CR3 はこのプロセスの表である。
    let mut table = unsafe { ActivePageTable::current(direct_map) };
    let attributes = PagePermissions::user_program(writable, false);
    let free_before = allocator.free_frame_count();
    let mut mapped = 0u64;
    let mut failed = false;
    while mapped < bytes {
        let page = base + mapped;
        let Some(frame) = allocator.allocate_frame() else {
            failed = true;
            break;
        };
        let Some(virt) = common::addr::VirtAddr::new(page) else {
            let _ = allocator.deallocate_frame(frame);
            failed = true;
            break;
        };
        // **中身を 0 にしてからマップする**（前の住人の中身をユーザーへ渡さない。`brk` と同じ）。
        // SAFETY: いま取ったフレームで、direct map が覆っている。
        unsafe {
            core::ptr::write_bytes(
                direct_map.phys_to_virt(frame).as_u64() as *mut u8,
                0,
                PAGE_SIZE as usize,
            )
        };
        // SAFETY: 稼働中のページテーブルへ、ユーザーの範囲を、いま取ったフレームでマップする。
        if unsafe { table.map_4kib(virt, frame, attributes, allocator) }.is_err() {
            let _ = allocator.deallocate_frame(frame);
            failed = true;
            break;
        }
        mapped += PAGE_SIZE;
    }
    if failed {
        // **マップした分を外して返す**（中間表は破棄が集める）。
        let mut page = base;
        while page < base + mapped {
            if let Some(virt) = common::addr::VirtAddr::new(page) {
                // SAFETY: いまマップしたページを外し、フレームを返す。
                if let Ok(unmapped) = unsafe { table.unmap_4kib(virt) } {
                    let _ = allocator.deallocate_frame(unmapped.frame);
                }
            }
            page += PAGE_SIZE;
        }
        let _ = crate::mappings::with_current(|map| map.release_whole(base, bytes));
    }
    let taken = free_before.saturating_sub(allocator.free_frame_count());
    crate::userland::note_post_load_frames(taken as usize);
    if failed {
        (-ENOMEM) as u64
    } else {
        base
    }
}

/// 1 回の無名の `mmap` の上限（16 MiB）。その場でマップするので、大きい要求は時間とフレームをまとめて取る。
/// 越える要求は `-ENOMEM`。遅延してマップする形は `docs/deferred-decisions.md`。
const ANONYMOUS_MMAP_MAX: u64 = 16 * 1024 * 1024;

/// `munmap(addr, len)`（2026-10-06。`ADR-0082`）。
///
/// - 範囲に掛かる無名のマッピングを外す。一部にだけ掛かるマッピングは、残る部分を分けて表に戻す。ページを外してフレームを返す。
/// - 範囲にどのマッピングも掛かっていなければ 0（Linux と同じ）。
/// - 共有メモリのマッピングも外す（2026-10-30。一部だけでもよい）。リーフを外すだけでフレームは返さず、`crate::shm` が
///   マップしたページの数を引く（フレームは、fd とマップしたページが全部無くなり、TLB の世代が退いてから返る）。
/// - イメージ・スタック・ガードページ・ヒープ・画面に掛かる範囲は `-EINVAL`（何も変えない）。ヒープは `brk` が持つので外さない。
///   画面は、バックバッファの扱いが要る（`docs/deferred-decisions.md`）。
///
/// # Safety
///
/// 呼び出し元契約により `direct_map` は有効で、遠征の中なので CR3 はこのプロセスのもの。
#[inline(never)]
unsafe fn munmap_from_ring3(
    addr: u64,
    len: u64,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    use crate::mappings::{MappingKind, PAGE_SIZE};

    if len == 0 || !addr.is_multiple_of(PAGE_SIZE) {
        return (-EINVAL) as u64;
    }
    // **切り上げが 2^64 を越える長さは `-EINVAL`**（2026-10-08。Linux と同じ答え。あふれを見ずに掛けると、検査のビルドでは
    // カーネルが止まっていた）。
    let Some(bytes) = crate::mappings::page_rounded(len) else {
        return (-EINVAL) as u64;
    };
    // **上限を越える範囲は `-EINVAL`**（2026-10-07。Linux と同じ答え。表に無い範囲なので外すものは無いが、アドレスを見ずに通すと
    // 「成功」と答えることになる）。
    if exceeds_user_limit(addr, bytes) {
        return (-EINVAL) as u64;
    }
    // **表を変える前に借りる**（2026-10-08。[`borrow_allocator`]）。
    let Some(mut allocator) = borrow_allocator(bkl) else {
        return (-ENOMEM) as u64;
    };
    // SAFETY: 呼び出し元契約をそのまま渡す。
    match unsafe {
        release_range_and_unmap(
            addr,
            bytes,
            MappingKind::can_unmap,
            direct_map,
            &mut allocator,
        )
    } {
        Ok(()) => 0,
        Err(error) => errno_for_map(error),
    }
}

/// `mprotect(addr, len, prot)`（2026-10-06。`ADR-0082`）。**範囲に掛かるマッピングの、書けるか・マップしてあるかを変える。**
///
/// - `addr` はページの境界（でなければ `-EINVAL`）。`len` が 0 なら、何も見ずに 0 を返す（2026-10-09。Linux の
///   `do_mprotect_pkey` と同じ順序で、整列の確かめの後、`prot` の確かめと範囲の確かめの前。以前は `-EINVAL` だった）。
///   `PROT_GROWSDOWN` と `PROT_GROWSUP` を両方立てた `prot` は、その前に `-EINVAL`（Linux と同じ）。
/// - `prot` の知らないビットは、あふれの確かめの後で `-EINVAL`（2026-10-09。Linux の `arch_validate_prot`）。`PROT_SEM` は受ける。
/// - `len` はページへ切り上げる。範囲の全部がマッピングで覆われていなければ `-ENOMEM`（Linux と同じ）。
/// - `PROT_GROWSDOWN`（2026-10-10。Linux の `do_mprotect_pkey`）: 範囲に掛かるいちばん低いマッピングがスタックなら、範囲の始まりを
///   そのマッピングの先頭まで広げる（Linux のメインのスタックは `VM_GROWSDOWN` で、glibc は実行できるスタックを作るときにこの形で
///   呼ぶ）。スタックでないマッピングなら `-EINVAL`、掛かるマッピングが無ければ `-ENOMEM`。`PROT_GROWSUP` は、範囲の始まりにマッピングが
///   在れば `-EINVAL`、無ければ `-ENOMEM`（上へ伸びるマッピングは無い。x86 の Linux も同じ）。
/// - `PROT_EXEC` は `-EPERM`——**書けるページを実行できるページにはしない**（W^X。`ADR-0071`。JIT は目指さない）。
///   **実行できるページ（`NX` が 0）を書ける形にする求めも `-EPERM`**——範囲の一部でもそのページが在れば、何も変えずに
///   断る。`PROT_EXEC` を付けない `mprotect` は、ページを実行できない形にする（Linux と同じ。実行を外す向きだけを許す）。
/// - `PROT_NONE`: リーフの `P` を落とし、フレームは持ったままにする（`entry::PTE_RETAINED`）。**読める形へ戻すと、同じ中身が戻る。**
///   初めからマップしていなかった無名のマッピング（`mmap(PROT_NONE)`）を読める形にするときは、その時点で 0 のフレームをマップする。
/// - 変えてよい種類は、無名・ヒープ・イメージ・スタック。ガードページ・共有メモリ・画面は `-EINVAL`（`docs/deferred-decisions.md`）。
/// - 変えたリーフは、この CPU の TLB から 1 本ずつ落とす（`invlpg`）。**プロセスは 1 つの CPU に留まるので、ほかの CPU は
///   見ない**——スレッドが入ると、この前提は崩れる（`docs/deferred-decisions.md`）。
///
/// # Safety
///
/// 呼び出し元契約により `direct_map` は有効で、遠征の中なので CR3 はこのプロセスのもの。
#[inline(never)]
unsafe fn mprotect_from_ring3(
    addr: u64,
    len: u64,
    prot: u64,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    use crate::arch::x86_64::ActivePageTable;
    use crate::mappings::{MappingKind, Released, PAGE_SIZE};
    use crate::paging::permissions::PagePermissions;

    // **Linux の `do_mprotect_pkey` と同じ順に見る**（2026-10-09）: 上下に伸びる印の両立 → 整列 → 長さ 0。
    if prot & (PROT_GROWSDOWN | PROT_GROWSUP) == PROT_GROWSDOWN | PROT_GROWSUP {
        return (-EINVAL) as u64;
    }
    if !addr.is_multiple_of(PAGE_SIZE) {
        return (-EINVAL) as u64;
    }
    if len == 0 {
        return 0;
    }
    // **切り上げが 2^64 を越える長さは `-ENOMEM`**（2026-10-08。Linux は末尾があふれる範囲を同じ答えで断る）。
    let Some(bytes) = crate::mappings::page_rounded(len) else {
        return (-ENOMEM) as u64;
    };
    // **知らないビットは `-EINVAL`**（2026-10-09。Linux の `arch_validate_prot`。x86 は汎用の形で、上下に伸びる印を外した
    // 残りが `PROT_READ`・`PROT_WRITE`・`PROT_EXEC`・`PROT_SEM` のどれかであること。`PROT_SEM` は受けて、何もしない）。
    // 長さ 0 の 0 と、あふれの `-ENOMEM` より後である（Linux と同じ順）。
    if prot & !(PROT_GROWSDOWN | PROT_GROWSUP) & !(PROT_READ | PROT_WRITE | PROT_EXEC | PROT_SEM)
        != 0
    {
        return (-EINVAL) as u64;
    }
    // 破壊テスト (2026-10-06, mprotect-allows-exec-test): `PROT_EXEC` を断らない（W と X を同時に通す形）。
    // **知らないビットの後に見る**（2026-10-09）。Linux には無い答えで（W^X。`ADR-0071`）、Linux の順の確かめを先に済ませる。
    if prot & PROT_EXEC != 0 && !cfg!(feature = "mprotect-allows-exec-test") {
        return (-EPERM) as u64;
    }
    // **上限を越える範囲は `-ENOMEM`**（2026-10-07。Linux はマッピングの無い範囲として同じ答えを返す）。
    if exceeds_user_limit(addr, bytes) {
        return (-ENOMEM) as u64;
    }
    let writable = prot & PROT_WRITE != 0;
    let present = prot & (PROT_READ | PROT_WRITE) != 0;
    // **引数だけの確かめの直後に借りる**（2026-10-08。[`borrow_allocator`]）。ここから下は、ページテーブル（W^X の確かめ）と
    // マッピングテーブルを読むので、借りて（眠ったなら起きて）から読む。以前は表を変えた後で借りていて、借りられないと、
    // 表は新しい保護なのにページテーブルは古いまま失敗を返していた。
    let Some(mut loan) = borrow_allocator(bkl) else {
        return (-ENOMEM) as u64;
    };
    let allocator: &mut crate::frame_allocator::FrameAllocator = &mut loan;
    // **上下に伸びる印**（2026-10-10。Linux の `do_mprotect_pkey`）。マッピングテーブルを読むので、借りた後に見る。権限を
    // 変える確かめ（W^X）より前である（Linux も、マッピングを探して範囲を広げてから、マッピングごとの権限を見る）。上限の確かめを
    // 通っているので、末尾の足し算はあふれない。広げても末尾は変わらない。
    let (addr, bytes) = if prot & (PROT_GROWSDOWN | PROT_GROWSUP) != 0 {
        let end = addr + bytes;
        let grows_down = prot & PROT_GROWSDOWN != 0;
        match crate::mappings::with_current(|map| map.grown_start(addr, end, grows_down)) {
            Ok(start) => (start, end - start),
            Err(error) => return errno_for_map(error),
        }
    } else {
        (addr, bytes)
    };
    // SAFETY: 遠征の中なので CR3 はこのプロセスの表である。
    let mut table = unsafe { ActivePageTable::current(direct_map) };
    // 破壊テスト (2026-10-06, mprotect-writable-code-test): 実行できるページを書ける形にする求めを断らない。
    // 自分のコードのページへ `PROT_READ|PROT_WRITE` を打った `syscall-test` は、戻った次の命令の取り出しで落ちる
    // （`set_leaf_access` が実行禁止を立てるため）。
    if writable
        && !cfg!(feature = "mprotect-writable-code-test")
        && range_holds_an_executable_page(&table, addr, bytes)
    {
        return (-EPERM) as u64;
    }
    // **読める形にするとき、マップしていない無名のページに要るフレームが足りるかを、表を変える前に見る**（2026-10-08）。足りなければ
    // 何も変えずに `-ENOMEM`。途中で尽きると、表は読める形なのに、ページがマップされていない所が残る。借りている間は、ほかに
    // 取る者が居ないので、数えた空きは減らない。
    if present {
        let needed = frames_for_unmapped_anonymous(&table, addr, bytes);
        let tables = page_tables_for(addr, bytes, needed);
        if needed > 0 && allocator.free_frame_count() < (needed + tables) as u64 {
            return (-ENOMEM) as u64;
        }
    }
    let mut pieces: Released = [None; crate::mappings::MAX_MAPPINGS];
    let count = match crate::mappings::with_current(|map| {
        map.change_protection(addr, bytes, writable, present, &mut pieces)
    }) {
        Ok(count) => count,
        Err(error) => return errno_for_map(error),
    };
    let free_before = allocator.free_frame_count();
    let mut outcome = 0u64;
    'pieces: for piece in pieces.iter().take(count).flatten() {
        let mut page = piece.start;
        while page < piece.end {
            let Some(virt) = common::addr::VirtAddr::new(page) else {
                outcome = (-EINVAL) as u64;
                break 'pieces;
            };
            // 破壊テスト (2026-10-06, mprotect-none-discards-test): `PROT_NONE` で、リーフを外してフレームを返す（中身を
            // 捨てる形。読める形へ戻すと 0 のページが来る）。
            #[cfg(feature = "mprotect-none-discards-test")]
            if !present {
                // SAFETY: 稼働中のページテーブルから、このプロセスのページを外し、フレームを返す（破壊テストだけ）。
                if let Ok(unmapped) = unsafe { table.unmap_4kib(virt) } {
                    let _ = allocator.deallocate_frame(unmapped.frame);
                }
                page += PAGE_SIZE;
                continue;
            }
            // SAFETY: 稼働中のページテーブルの、このプロセスのリーフを書き換える（マップしていないリーフは `NotMapped` で返る）。
            let changed = unsafe { table.set_leaf_access(virt, writable, present) };
            if changed.is_err() {
                // **マップしていないページ**（`mmap(PROT_NONE)` の無名のマッピング）。読める形にするなら、ここで 0 のフレームをマップする。
                if present && piece.kind == MappingKind::Anonymous {
                    let Some(frame) = allocator.allocate_frame() else {
                        outcome = (-ENOMEM) as u64;
                        break 'pieces;
                    };
                    // SAFETY: いま取ったフレームで、direct map が覆っている。
                    unsafe {
                        core::ptr::write_bytes(
                            direct_map.phys_to_virt(frame).as_u64() as *mut u8,
                            0,
                            PAGE_SIZE as usize,
                        )
                    };
                    let attributes = PagePermissions::user_program(writable, false);
                    // SAFETY: 稼働中のページテーブルへ、ユーザーの範囲を、いま取ったフレームでマップする。
                    if unsafe { table.map_4kib(virt, frame, attributes, allocator) }.is_err() {
                        let _ = allocator.deallocate_frame(frame);
                        outcome = (-ENOMEM) as u64;
                        break 'pieces;
                    }
                } else if present {
                    // イメージ・スタック・ヒープは、マップしていないページを持たないはずである。
                    outcome = (-ENOMEM) as u64;
                    break 'pieces;
                }
            }
            page += PAGE_SIZE;
        }
    }
    let taken = free_before.saturating_sub(allocator.free_frame_count());
    crate::userland::note_post_load_frames(taken as usize);
    outcome
}

/// `[addr, addr + bytes)` のうち、無名のマッピングの中で、ページテーブルのリーフがマップされていないページの数（2026-10-08）。`mprotect` が
/// 読める形にするとき、ここで 0 のフレームをマップする。**`PTE_RETAINED` のリーフ（`PROT_NONE` でフレームを持ったまま）も数える**
/// ——翻訳ではマップされていないリーフと区別が付かないので、多めに見積もる（足りるかを見るだけなので、多めでよい）。
fn frames_for_unmapped_anonymous(
    table: &crate::arch::x86_64::ActivePageTable,
    addr: u64,
    bytes: u64,
) -> usize {
    use crate::mappings::{MappingKind, PAGE_SIZE};

    let mut count = 0;
    let mut page = addr;
    while page < addr.saturating_add(bytes) {
        let anonymous = crate::mappings::with_current(|map| {
            map.find(page)
                .is_some_and(|m| m.kind == MappingKind::Anonymous)
        });
        if anonymous {
            if let Some(virt) = common::addr::VirtAddr::new(page) {
                if !matches!(table.translate(virt), Ok(Some(_))) {
                    count += 1;
                }
            }
        }
        page = page.saturating_add(PAGE_SIZE);
    }
    count
}

/// `[addr, addr + bytes)` の中で `pages` 枚のリーフを新しくマップするときに、多くても要る中間テーブルの数（2026-10-08）。
///
/// **`mprotect` は、複数のマッピングにまたがる範囲を受ける**（範囲の全部がマッピングで覆われていればよい）。マッピングはマッピングテーブルの
/// [`crate::mappings::MAX_MAPPINGS`]（64）欄までで、無名のマッピングは 1 つ [`ANONYMOUS_MMAP_MAX`]（16 MiB）までなので、マップして
/// いない無名のページを含む範囲は、最大で 64 × 16 MiB = 1 GiB になる。マップしていないページは、その中に散らばりうる
/// （1 ページずつのマッピングが、別々の 2 MiB の区切りに 64 個並ぶ形）。ヒープ・イメージ・スタックのマッピングも範囲に入りうるので、
/// 範囲そのものはもっと長くなりうる。
///
/// **見積もりの根拠。** `map_4kib` が新しいリーフ 1 枚のために取るのは、PT・PD・PDPT が 1 枚ずつまでである（PML4 は空間を
/// 作るときに在る）。そして、新しく取る PT は範囲が触れる 2 MiB の区切りの数まで、PD は 1 GiB の区切りの数まで、PDPT は
/// 512 GiB の区切りの数までである。段ごとに「リーフの数」と「区切りの数」の小さい方を足すので、散らばったリーフでも、長い範囲でも
/// 足りる。**以前の見積もり（512 枚ごとに PT 1 枚と、両端で 6 枚）は、散らばったリーフで足りなかった**（64 枚が別々の 2 MiB に
/// 在れば、PT が 64 枚要る）。
fn page_tables_for(addr: u64, bytes: u64, pages: usize) -> usize {
    if bytes == 0 {
        return 0;
    }
    let last = addr.saturating_add(bytes - 1);
    let regions = |size: u64| (last / size - addr / size + 1) as usize;
    pages.min(regions(1 << 21)) + pages.min(regions(1 << 30)) + pages.min(regions(1 << 39))
}

/// `[addr, addr + bytes)` に、実行できるページ（マップしてあって `NX` が 0）が 1 つでも在るか（2026-10-06。W^X）。
///
/// `mprotect` が `PROT_WRITE` を求めたとき、**表を変える前に**見る——一部でも在れば、何も変えずに断るためである。
/// マップしていないページと、扱えないアドレスは数えない（前者は `mprotect` の本体が扱い、後者は表の側が断る）。
/// 実行できるかは、翻訳の結果（`Translation::is_executable`）で見る。
fn range_holds_an_executable_page(
    table: &crate::arch::x86_64::ActivePageTable,
    addr: u64,
    bytes: u64,
) -> bool {
    use crate::mappings::PAGE_SIZE;

    let mut page = addr;
    while page < addr.saturating_add(bytes) {
        if let Some(virt) = common::addr::VirtAddr::new(page) {
            if let Ok(Some(translation)) = table.translate(virt) {
                if translation.is_executable() {
                    return true;
                }
            }
        }
        page = page.saturating_add(PAGE_SIZE);
    }
    false
}

/// ユーザーのマッピングを置いてよいアドレスの下限（2026-10-07）。Linux の `mmap_min_addr` の既定（64 KiB）と同じ。**アドレス 0 の近くへ
/// `MAP_FIXED` でマップさせない**（ヌルの参照が有効なアドレスにならないように）。
const USER_MAPPING_MIN: u64 = 0x1_0000;

/// `addr` から `bytes` の範囲が、ユーザーのアドレスの上限（`USER_ADDRESS_LIMIT`。Linux の `TASK_SIZE_MAX` に同じで、`syscall`
/// 命令の戻り先の確かめと同じ値）を越えるか（2026-10-07。`ADR-0082` の Addendum）。**`mmap(MAP_FIXED)`・`munmap`・
/// `mprotect` の入口で見る**——実測で、`MAP_FIXED` が上限のページと上限をまたぐ範囲をマップして書かせ、マッピングの無いカーネルの
/// アドレスにも「マップした」と答えていた（マッピングテーブルはアドレスを見ず、ページテーブルの操作は上半分へも届く）。足し算があふれる形（末尾が 2^64 を越える）も越えたと扱う。
/// **上限は範囲の終端で、その値を含まない**——末尾が上限ちょうどの範囲は越えていない（2026-10-09 に、`mmap` が配る範囲の
/// 終わりと意味を揃えた。`USER_ADDRESS_LIMIT` の doc）。
fn exceeds_user_limit(addr: u64, bytes: u64) -> bool {
    use crate::arch::x86_64::USER_ADDRESS_LIMIT;
    // 破壊テスト (2026-10-07, mmap-fixed-ignores-user-limit-test): 上限を見ない（直す前の形）。`syscall-test` が 121 番で止まる。
    if cfg!(feature = "mmap-fixed-ignores-user-limit-test") {
        return false;
    }
    addr.checked_add(bytes)
        .is_none_or(|end| end > USER_ADDRESS_LIMIT)
}

/// `MAP_FIXED` の置き方。
#[derive(Clone, Copy, PartialEq, Eq)]
enum FixedPlacement {
    /// 重なるマッピングを外してから置く（`MAP_FIXED`）。
    Replace,
    /// 重なるマッピングが在れば置かない（`MAP_FIXED_NOREPLACE`。`-EEXIST`）。
    OnlyIfFree,
}

/// `MAP_FIXED` のために、`addr` から `bytes` の範囲に掛かるマッピングを外す（2026-10-06）。
///
/// 外してよいのは、無名のマッピングと `brk` のヒープである（`MappingKind::can_be_replaced`。イメージ・スタック・ガードページ・
/// 共有メモリ・画面は `-EINVAL`）。**ヒープの上へ置けるのは、musl の `malloc` が `brk` の先頭に見張りを置くためである**
/// （2026-10-04 の `strace`。`mmap(brk の先頭, 4096, PROT_NONE, MAP_PRIVATE|MAP_FIXED|MAP_ANONYMOUS)`）。
///
/// # Safety
///
/// 呼び出し元契約により `direct_map` は有効で、遠征の中なので CR3 はこのプロセスのもの。
unsafe fn replace_range_for_fixed(
    addr: u64,
    bytes: u64,
    direct_map: DirectMap,
    allocator: &mut crate::frame_allocator::FrameAllocator,
) -> Result<(), crate::mappings::MapError> {
    // SAFETY: 呼び出し元契約をそのまま渡す。
    unsafe {
        release_range_and_unmap(
            addr,
            bytes,
            crate::mappings::MappingKind::can_be_replaced,
            direct_map,
            allocator,
        )
    }
}

/// 範囲に掛かるマッピングを表から外し（残る部分は分けて戻す）、マップしてあったページを外してフレームを返す（2026-10-06）。
/// `munmap` と `MAP_FIXED` の共通の本体。
///
/// **ヒープのページを外したときは、`brk` の会計（`user-heap:` の行）には入れない**——あれは `brk` だけの会計である。
/// 返したフレームは、空間の会計（`note_post_load_frames_returned`）から引く。
///
/// **アロケータは呼び手が先に借りて渡す**（2026-10-08）。以前は表から外した後で借りていて、借りられないと、表からは消えたのに
/// ページはマップされたまま（フレームも持ったまま）で失敗を返していた。
///
/// # Safety
///
/// 呼び出し元契約により `direct_map` は有効で、遠征の中なので CR3 はこのプロセスのもの。
unsafe fn release_range_and_unmap(
    addr: u64,
    bytes: u64,
    may_remove: impl Fn(crate::mappings::MappingKind) -> bool,
    direct_map: DirectMap,
    allocator: &mut crate::frame_allocator::FrameAllocator,
) -> Result<(), crate::mappings::MapError> {
    use crate::arch::x86_64::ActivePageTable;
    use crate::mappings::{Released, PAGE_SIZE};

    let mut released: Released = [None; crate::mappings::MAX_MAPPINGS];
    let count = crate::mappings::with_current(|map| {
        map.release_range(addr, bytes, &may_remove, &mut released)
    })?;
    if count == 0 {
        return Ok(());
    }
    // SAFETY: 遠征の中なので CR3 はこのプロセスの表である。
    let mut table = unsafe { ActivePageTable::current(direct_map) };
    let mut returned = 0usize;
    for piece in released.iter().take(count).flatten() {
        // **マップしていない断片も、ページテーブルのリーフを見て外す**（2026-10-08）。表の `present` が偽の断片には 2 通りある——
        // `mmap(PROT_NONE)` で範囲だけ取って何もマップしていないページ（リーフが無い。`unmap_4kib` は `NotMapped` を返す）と、
        // `mprotect(PROT_NONE)` でフレームを持ったまま `P` を落としたページ（`PTE_RETAINED` のリーフ。`unmap_4kib` が外して
        // フレームを返す）。どちらかはリーフが知っているので、表には持たない（1 つの断片の中で混ざりうる）。
        // 破壊テスト (2026-10-08, munmap-skips-retained-test): マップしていない断片を飛ばす（直す前の形）。`PTE_RETAINED` のリーフが
        // 残り、同じアドレスへマップし直すと `map_4kib` が断って、`syscall-test` が 124 番で止まる。
        if !piece.present && cfg!(feature = "munmap-skips-retained-test") {
            continue;
        }
        // **共有メモリの断片は、リーフを外すだけでフレームは返さない**（2026-10-30。持ち主は `crate::shm`）。外したページの数を
        // 引き、最後のページなら `crate::shm` が TLB の世代を上げて控える（フレームは、その世代を全部の CPU が通り過ぎてから
        // 返る）。
        if let crate::mappings::MappingKind::SharedMemory { shm } = piece.kind {
            let mut page = piece.start;
            while page < piece.end {
                if let Some(virt) = common::addr::VirtAddr::new(page) {
                    // SAFETY: 稼働中のページテーブルから、このプロセスの共有メモリのページを外す。フレームは持ち主
                    // （`crate::shm`）が参照の数で返すので、ここでは返さない。この CPU の TLB からは `unmap_4kib` が消す。
                    let _ = unsafe { table.unmap_4kib(virt) };
                }
                page += PAGE_SIZE;
            }
            // 破壊テスト (2026-10-30, shm-munmap-keeps-maps-test): 外したページを引かない。フレームが返らず、
            // `wl-shm-mapping-refs-rust` が共有メモリの上限で `memfd_create` に断られる。
            if !cfg!(feature = "shm-munmap-keeps-maps-test") {
                crate::shm::map_detach(shm, piece.pages() as u32);
            }
            continue;
        }
        let mut page = piece.start;
        while page < piece.end {
            if let Some(virt) = common::addr::VirtAddr::new(page) {
                // SAFETY: 稼働中のページテーブルから、このプロセスのページ（無名か `brk` の）を外し、フレームを返す（`brk` が縮む
                // ときと同じ。この CPU の TLB からは `unmap_4kib` が消し、プロセスは 1 つの CPU に留まる）。
                if let Ok(unmapped) = unsafe { table.unmap_4kib(virt) } {
                    // 破壊テスト (2026-10-06, munmap-keeps-frames-test): 外したフレームをアロケータへ返さない。
                    // プロセスが終わった後の会計（取った数と検疫に届いた数）が釣り合わなくなる。
                    if !cfg!(feature = "munmap-keeps-frames-test") {
                        let _ = allocator.deallocate_frame(unmapped.frame);
                    }
                    returned += 1;
                    // **`brk` が取ったページなら、`brk` の返した数にも足す**（`user-heap:` の行の「取った数と返した数が
                    // 釣り合う」を保つ。取ったのは `brk` で、返す道が `MAP_FIXED` だっただけである）。
                    if piece.kind == crate::mappings::MappingKind::Heap {
                        crate::userland::with_current_heap(|heap| heap.note_given());
                    }
                }
            }
            page += PAGE_SIZE;
        }
    }
    crate::userland::note_post_load_frames_returned(returned);
    Ok(())
}

/// fd から共有メモリの添字を引く。**共有メモリでなければ `Err(-EBADF)`。**
/// `SCM_RIGHTS` で渡す途中の fd の数を足せなかった行（2026-11-04。起きないはずの形。`crate::vfs::CarriedFd::hold` の doc）。
#[inline(never)]
#[cold]
fn report_carried_fd_not_held(fd: u64, carried: crate::vfs::CarriedFd) {
    serial_line(format_args!(
        "[ERROR] sendmsg: fd {fd} ({carried:?}) was queued for SCM_RIGHTS but its count could not be raised; the reader may see \
         end of file early, or the end may be released while still in use"
    ));
}

/// `SCM_RIGHTS` で渡す fd の形（2026-11-04）。**運べるのは共有メモリとパイプの端で、それ以外の fd と無い fd は `-EBADF`**
/// （運べない種類の扱いは、共有メモリだけを運んだときから変えていない）。
fn carried_fd_of(fd: u64) -> Result<crate::vfs::CarriedFd, u64> {
    let found = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(crate::vfs::CarriedFd::of)
    });
    found.ok_or((-EBADF) as u64)
}

fn shm_of(fd: u64) -> Result<u8, u64> {
    let found = crate::vfs::with_current_files(|files| {
        files.get(fd as usize).ok().and_then(|file| match file {
            crate::vfs::File::Shm { shm, .. } => Some(*shm),
            _ => None,
        })
    });
    found.ok_or((-EBADF) as u64)
}

/// [`SYS_MEMFD_CREATE`] の本体。**無名の共有メモリを作り、最小の空き fd に据える。**
///
/// - `flags` は `MFD_CLOEXEC` と `MFD_ALLOW_SEALING` だけを受ける。ほかのビットは `-EINVAL`（2026-10-20。以前は見なかった）。
/// - 名前は長さだけを確かめて持たない——NUL を除いて [`MFD_NAME_MAX_LEN`]（249）バイトを越えたら `-EINVAL`、読めなければ
///   `-EFAULT`（Linux と同じ順。`flags` が先）。Linux は `/proc` の表示に使うだけで、ZeikOS には `/proc` が無い。
/// - `MFD_ALLOW_SEALING` が無ければ、最初から `F_SEAL_SEAL` を持つ（`crate::shm::initial_seals`）。
/// - `MFD_CLOEXEC` は fd の `FD_CLOEXEC` の印に持つ（`exec` が無いので効き目は無い。`fcntl(F_GETFD)` が答える）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn memfd_create_from_ring3(
    name: u64,
    flags: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if flags & !(MFD_CLOEXEC | MFD_ALLOW_SEALING) != 0 {
        return (-EINVAL) as u64;
    }
    // **NUL まで読む。収まらなければ長すぎる**（受け皿は名前の上限と NUL の分）。
    let mut buf = [0u8; MFD_NAME_MAX_LEN + 1];
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。`copy_user_string` はページごとに確かめてから読む。
    match unsafe { copy_user_string(&mut buf, name, page_table_root, direct_map) } {
        Ok(_) => {}
        Err(E2BIG) => return (-EINVAL) as u64,
        Err(errno) => return (-errno) as u64,
    }
    // **欄が無ければ、返す途中の分を返してから 1 度だけ作り直す**（2026-10-30。[`release_shm_before_refusing`]）。
    let shm = match crate::shm::create(flags & MFD_ALLOW_SEALING != 0) {
        Some(shm) => shm,
        None if release_shm_before_refusing(bkl) => {
            match crate::shm::create(flags & MFD_ALLOW_SEALING != 0) {
                Some(shm) => shm,
                None => return (-ENOMEM) as u64,
            }
        }
        None => return (-ENOMEM) as u64,
    };
    let inserted = crate::vfs::with_current_files(|files| {
        files.insert_with_cloexec(
            crate::vfs::File::Shm { shm, offset: 0 },
            flags & MFD_CLOEXEC != 0,
        )
    });
    match inserted {
        Ok(fd) => fd as u64,
        Err(error) => {
            crate::shm::detach(shm);
            (-errno_for_file_table(error)) as u64
        }
    }
}

/// [`SYS_FTRUNCATE`] の本体。**共有メモリの大きさを据える（足りないページを取る）。** 向きごとの扱いは
/// [`crate::shm::set_size`] の doc（2026-10-26。伸ばす向きを受けた。`ADR-0065` の Addendum）。
#[inline(never)]
fn ftruncate_from_ring3(fd: u64, size: u64, bkl: &mut Option<crate::bkl::BklGuard>) -> u64 {
    set_memfd_size(fd, size, SizeChange::Any, bkl)
}

/// memfd の大きさの変え方（2026-12-15）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum SizeChange {
    /// `ftruncate`。伸ばすことも縮めることもある。
    Any,
    /// `write` が終わりより先へ書く前。**今の大きさが既に `size` 以上なら何もしない**——アロケータを待つ間（BKL を放す）に、
    /// 同じ memfd を別のスレッドがもっと大きく伸ばしていたら、それを縮めない。
    GrowOnly,
}

/// memfd の大きさを `size` にする（2026-12-15。[`ftruncate_from_ring3`] と [`write_to_memfd`] が使う）。
fn set_memfd_size(
    fd: u64,
    size: u64,
    change: SizeChange,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // **断る前に 1 度だけ、返す途中の共有メモリを返して（世代を待って）やり直す**（2026-10-30）——全体の上限かフレームの
    // 不足（`NoRoom`）と、縮める向きで世代を待つとき（`NotRetired`）である。待つ間は BKL を放すので、やり直しは fd の表から
    // 読み直す（2026-10-23 の決まり。待った後に、待つ前に読んだものを使わない）。
    for attempt in 0..2 {
        // **fd の表を読む前に借りる**（2026-10-08。[`borrow_allocator`]。借りられるまで待つ。引数だけの確かめは無い）。
        let Some(mut allocator) = borrow_allocator(bkl) else {
            return (-ENOMEM) as u64;
        };
        let shm = match shm_of(fd) {
            Ok(shm) => shm,
            Err(errno) => return errno,
        };
        // **伸ばすだけのときは、待った後の大きさを見る**（2026-12-15）。ここから `set_size` までは BKL を放さないので、
        // 見た大きさのまま変える。
        if change == SizeChange::GrowOnly && crate::shm::size_of(shm).is_some_and(|now| now >= size)
        {
            return 0;
        }
        let outcome = crate::shm::set_size(shm, size, &mut allocator);
        // 待つ前に返す（待つ間、アロケータを持たない）。
        drop(allocator);
        match outcome {
            crate::shm::TruncateOutcome::Pages(_) => return 0,
            crate::shm::TruncateOutcome::TooLarge => return (-EFBIG) as u64,
            crate::shm::TruncateOutcome::Sealed => return (-EPERM) as u64,
            crate::shm::TruncateOutcome::NoRoom
                if attempt == 0 && release_shm_before_refusing(bkl) => {}
            crate::shm::TruncateOutcome::NoRoom => return (-ENOMEM) as u64,
            crate::shm::TruncateOutcome::NotRetired(generation)
                if attempt == 0 && wait_for_shm_generation(generation, bkl) => {}
            // 待っても世代が退かない（上限を越えた。プロセスの終わりの印が立った）。縮めずに `-ENOMEM` を返す。
            crate::shm::TruncateOutcome::NotRetired(_) => return (-ENOMEM) as u64,
            crate::shm::TruncateOutcome::Shrink => return report_shrink_refused(shm, size),
            crate::shm::TruncateOutcome::NoShm => return (-EBADF) as u64,
        }
    }
    (-ENOMEM) as u64
}

/// 返す途中の共有メモリの世代を待つ上限（ティック。2026-10-30）。世代は、全部の CPU が 1 ティック以内に BKL を通って
/// 進めるので、2 ティックで足りる。余裕を見て 4 にした。
const SHM_GENERATION_WAIT_LIMIT_TICKS: u64 = 4;

/// TLB の世代 `generation` を全部の CPU が通り過ぎるまで、1 ティックずつ眠って待つ（2026-10-30）。通り過ぎたら真。
/// 上限（[`SHM_GENERATION_WAIT_LIMIT_TICKS`]）を越えたか、プロセスの終わりの印が立ったら偽。
///
/// **眠る間は BKL を放す**（[`sleep_until_ticks`]）。自分の CPU の世代は、起きて BKL を取り直すときに進む
/// （`crate::bkl` の `flush_if_generation_is_stale`）。ほかの CPU は、タイマの入口で進める。
///
/// 破壊テスト (2026-10-30, shm-release-ignores-generation-test): `crate::shm` の側で世代を見ないので、ここへは来ない。
fn wait_for_shm_generation(generation: u64, bkl: &mut Option<crate::bkl::BklGuard>) -> bool {
    for _ in 0..SHM_GENERATION_WAIT_LIMIT_TICKS {
        if crate::bkl::generation_is_retired(generation) {
            return true;
        }
        if bkl.is_none()
            || sleep_until_ticks(
                crate::arch::x86_64::monotonic_ticks().saturating_add(1),
                bkl,
            ) == Woke::ProcessEnded
        {
            return false;
        }
    }
    crate::bkl::generation_is_retired(generation)
}

/// 共有メモリの欄・全体の上限・フレームが足りずに断る前に、返す途中の共有メモリを返す（2026-10-30。`ADR-0065` の
/// Addendum）。返せるものが無ければ、返す途中の分が待っている世代を待ってから返す。**何か返せたら真**（呼び手は 1 度だけ
/// やり直す）。返す途中の分が無ければ、待たずに偽。
///
/// 返す途中の分は、最後に外したときの TLB の世代を全部の CPU が通り過ぎるまで返らない。すぐに「作る→マップ→閉じる→外す」を
/// 繰り返すと、前の回の分がまだ返っていないので、待たないと上限に当たる。
fn release_shm_before_refusing(bkl: &mut Option<crate::bkl::BklGuard>) -> bool {
    if !crate::shm::release_pending_exists() {
        return false;
    }
    if crate::shm::release_pending() > 0 {
        return true;
    }
    let Some(generation) = crate::shm::pending_generation() else {
        return false;
    };
    wait_for_shm_generation(generation, bkl) && crate::shm::release_pending() > 0
}

/// 共有メモリのマップしたページの数より多く引こうとしたことを、名指しして出す（2026-10-30。`crate::shm` の `map_detach` が
/// 呼ぶ）。**出てはいけない行である**（足す数と引く数が釣り合っていない）。
#[inline(never)]
#[cold]
pub fn report_shm_maps_underflow(shm: usize, mapped: u32, unmapping: u32) {
    serial_line(format_args!(
        "[ERROR] shm: shm {shm} has {mapped} mapped page(s) but {unmapping} are being unmapped; the counts of mmap and \
         munmap do not balance"
    ));
}

/// 共有メモリのフレームを、最後に外したときの TLB の世代を全部の CPU が通り過ぎる前に返そうとしたことを、名指しして出す
/// （2026-10-30。`crate::shm` の `free_frames` が、返す直前に確かめ直して呼ぶ）。**出てはいけない行である。**
#[inline(never)]
#[cold]
pub fn report_shm_released_before_retired(pages: usize, generation: u64) {
    serial_line(format_args!(
        "[ERROR] shm: {pages} shared page(s) went back to the allocator before every CPU passed the TLB generation          {generation} of their last unmap"
    ));
}

/// マップ中の memfd を縮める `ftruncate` を名指しして断る（2026-10-15。`ADR-0065` の Addendum。2026-10-30 からマップ中のとき
/// だけ）。**`-EINVAL`**——Linux は通し、外れたページに触ると `SIGBUS` になる（シグナルを配る段の後で合わせる）。
#[inline(never)]
#[cold]
fn report_shrink_refused(shm: u8, size: u64) -> u64 {
    let (pages, refs) = crate::shm::size_and_refs(shm).unwrap_or((0, 0));
    serial_line(format_args!(
        "shm: ftruncate refused: shm {shm} already has {pages} page(s) ({refs} reference(s)) and is mapped; the shrink \
         to {size} byte(s) is -EINVAL, so a mapped memfd is never shrunk"
    ));
    (-EINVAL) as u64
}

/// [`SYS_MMAP`] の本体。**共有メモリの fd を自分の空間の `MMAP_BASE` から上へマップする。**
/// **`addr` は見ない（マップする場所はカーネルが決める）。`offset` は 0 だけ。**
///
/// 破壊 (`ADR-0065`, shm-mmap-maps-nothing): 張らずにアドレスだけ返す。**読み書きが #PF になり、
/// 往復が成り立たない。**
///
/// # 安全性
///
/// 呼び出し元契約により `direct_map` は有効で、遠征の中なので CR3 はこのプロセスのもの。
#[inline(never)]
unsafe fn mmap_from_ring3(
    args: &[u64; 6],
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    use crate::arch::x86_64::ActivePageTable;
    use crate::paging::permissions::PagePermissions;

    // **6 つの引数は、レジスタの順のまま受ける**（2026-10-08。BKL を渡すようにして、引数が多すぎた）。
    let [addr, len, prot, flags, fd, offset] = *args;

    // **アドレスを指定する形は、無名のマッピングだけ受ける**（2026-10-06。fd を指定のアドレスへマップする形は `docs/deferred-decisions.md`）。
    // 指定の無い `addr`（ただのヒント）は見ない——置き場はカーネルが決める。
    let fixed = if flags & MAP_FIXED != 0 {
        Some(FixedPlacement::Replace)
    } else if flags & MAP_FIXED_NOREPLACE != 0 {
        Some(FixedPlacement::OnlyIfFree)
    } else {
        None
    };
    if fixed.is_some() && flags & MAP_ANONYMOUS == 0 {
        return (-EINVAL) as u64;
    }
    // **無名のマッピング**（2026-10-06）。fd と offset は見ない（Linux は fd に -1 を求めるが、無視する実装も多い）。
    if flags & MAP_ANONYMOUS != 0 {
        // SAFETY: 呼び出し元契約をそのまま渡す。
        return unsafe {
            mmap_anonymous_from_ring3(fixed.map(|how| (addr, how)), len, prot, direct_map, bkl)
        };
    }
    if offset != 0 {
        return (-EINVAL) as u64;
    }
    // **実行できる保護を求められたら断る**（2026-10-03）。**共有メモリも画面も、書けるか読むだけかでマッピング、実行は
    // させない。** 画面へ分かれる前に見るので、どちらの `mmap` にも効く。**今は、実行できる `mmap` を全部断っている**
    // ——Linux のプログラムをそのまま動かす段階では、ファイルをマップする `mmap` の「読んで実行する」を許し、断るのを
    // 「書けて実行もできる」だけにする必要がある（`docs/deferred-decisions.md`）。
    // 破壊テスト (mmap-allows-exec): 断らない（求めを無視して、実行できないリーフをマップする。以前の形）。
    if prot & PROT_EXEC != 0 && !cfg!(feature = "mmap-allows-exec-test") {
        return (-EPERM) as u64;
    }
    // **引数だけの確かめの直後に借りる**（2026-10-08。[`borrow_allocator`]）。ここから下は fd の表・共有メモリの表・
    // マッピングテーブルを読むので、借りて（眠ったなら起きて）から読む。以前はアドレスを予約した後で借りていて、借りられないと
    // 予約が残った（使われない範囲が表に残り、プロセスが終わるまで塞いだ）。
    let Some(mut loan) = borrow_allocator(bkl) else {
        return (-ENOMEM) as u64;
    };
    let allocator: &mut crate::frame_allocator::FrameAllocator = &mut loan;
    // **画面の fd ならバックバッファをマップする（`ADR-0066` の Y-c）。** **マップの仕方は共有メモリと同じ**
    // （`PTE_SHARED`）。
    if is_screen_fd(fd) {
        // SAFETY: 呼び出し元契約をそのまま渡す。
        return unsafe { mmap_screen_from_ring3(len, prot, direct_map, allocator) };
    }
    let shm = match shm_of(fd) {
        Ok(shm) => shm,
        Err(errno) => return errno,
    };
    // **フレームは 1 ページずつ引く**（2026-10-26。並びを丸ごとスタックへコピーすると、4,096 本で 32 KiB になる）。
    let Some((pages, shm_len)) = crate::shm::mapping_size(shm) else {
        return (-EINVAL) as u64;
    };
    // **要求は据えた大きさを越えない。**
    if len == 0 || len > shm_len {
        return (-EINVAL) as u64;
    }
    let want_pages = crate::shm::pages_for(len);
    if want_pages > pages {
        return (-EINVAL) as u64;
    }
    // **アドレスはマッピングテーブルから取る**（2026-10-06。`crate::mappings`。据えられていないプロセスでは断る）。
    let base = match crate::mappings::with_current(|map| {
        map.reserve(
            (want_pages * crate::shm::PAGE_SIZE) as u64,
            crate::mappings::MappingKind::SharedMemory { shm },
            prot & PROT_WRITE != 0,
            true,
        )
    }) {
        Ok(base) => base,
        Err(error) => return errno_for_map(error),
    };
    // **共有メモリのリーフに目印を立てる（`ADR-0065`）。** **`AddressSpace::detach` が集めず、`crate::shm` が
    // 参照数で返す。**
    let attributes = PagePermissions::user_shared(prot & PROT_WRITE != 0);
    // SAFETY: 遠征の中なので CR3 はこのプロセスの表である。
    let mut table = unsafe { ActivePageTable::current(direct_map) };
    // **載せた後に取った PT を数える（`ADR-0065` の (a)）。** **`map_4kib` が新しい領域へ
    // 中間表を取るので、その分を破棄の会計の `taken` に足す**——**リーフは共有フレームで
    // アロケータに触らないので、差は表の分だけである。**
    let free_before_map = allocator.free_frame_count();
    let mut outcome = base;
    let mut mapped = 0u64;
    for page in 0..want_pages {
        let Some(virt) = common::addr::VirtAddr::new(base + (page * crate::shm::PAGE_SIZE) as u64)
        else {
            outcome = (-EINVAL) as u64;
            break;
        };
        // 上で見たページ数の内側なので、引けないことは無い（BKL を放していない）。
        let Some(frame) = crate::shm::frame_at(shm, page) else {
            outcome = (-EINVAL) as u64;
            break;
        };
        // 破壊テスト (`ADR-0065`, shm-mmap-maps-nothing): マップしない。
        #[cfg(not(feature = "shm-mmap-maps-nothing"))]
        {
            // SAFETY: 稼働中のページテーブルへ、ユーザーの範囲を、共有メモリの物理ページでマップする。
            if unsafe { table.map_4kib(virt, frame, attributes, allocator) }.is_err() {
                outcome = (-ENOMEM) as u64;
                break;
            }
            crate::shm::note_mapped_page();
            mapped += 1;
        }
        #[cfg(feature = "shm-mmap-maps-nothing")]
        {
            let _ = (&mut table, frame, attributes, virt);
        }
    }
    if outcome != base {
        // SAFETY: いまマップした共有メモリのページを、同じ稼働中のページテーブルから外す。
        unsafe {
            undo_shared_mapping(
                &mut table,
                base,
                mapped,
                (want_pages * crate::shm::PAGE_SIZE) as u64,
            )
        };
    } else {
        // **マップし終えたページを数える**（2026-10-30。`crate::shm` の「マッピングの数と、返す時期」）。fd を全部閉じても、
        // マップしている間はフレームが返らない。上で引いたページの内側なので、実体は在る（BKL を放していない）。
        crate::shm::map_attach(shm, want_pages as u32);
    }
    let tables_taken = free_before_map.saturating_sub(allocator.free_frame_count());
    crate::userland::note_post_load_frames(tables_taken as usize);
    outcome
}

/// 共有のページ（共有メモリと画面のバックバッファ）をマップする途中で失敗したとき、マップした分を外し、表の予約を返す（2026-10-08）。
///
/// 以前は、予約とマップした分を残したまま失敗を返していた——表とページテーブルには、返したアドレスを使う者の居ないマッピングが残った。
/// **フレームは返さない**（共有メモリは参照数で、バックバッファはコンソールが持つ）。中間テーブルは残す（破棄が集め、空間の
/// 会計にも足してある）。
///
/// # Safety
///
/// `table` が稼働中のこのプロセスの表で、`[base, base + mapped * 4096)` が、いまマップした共有のページであること。
unsafe fn undo_shared_mapping(
    table: &mut crate::arch::x86_64::ActivePageTable,
    base: u64,
    mapped: u64,
    reserved_bytes: u64,
) {
    const PAGE: u64 = crate::frame_allocator::FRAME_SIZE;
    for page in 0..mapped {
        if let Some(virt) = common::addr::VirtAddr::new(base + page * PAGE) {
            // SAFETY: 呼び出し元契約（いまマップした共有のページ）。外したリーフのフレームは、持ち主が別に居るので返さない。
            let _ = unsafe { table.unmap_4kib(virt) };
        }
    }
    let _ = crate::mappings::with_current(|map| map.release_whole(base, reserved_bytes));
}

/// `msghdr` を読んで、iov の 1 本目と `SCM_RIGHTS` の fd 1 つを取り出す（`ADR-0065`）。
///
/// **形は Wayland が打つものに絞る**——**iov は 1 本、補助データは `SCM_RIGHTS` の fd 1 つ。**
/// **それ以外は `-EINVAL` で断る**（黙って別の形を通さない）。
struct ParsedMsg {
    /// `msg_name`（`recvmsg` が送り手の名前を書く置き場。NULL なら書かない）。
    name: u64,
    /// `msg_namelen`（置き場の長さ。`name` が NULL でなければ 0 以上）。
    namelen: i32,
    iov_base: u64,
    iov_len: u64,
    control: u64,
    controllen: u64,
    control_fd: Option<u64>,
}

/// `msghdr` の欄を読む（56 バイト）。**iov は 1 本だけ受ける。** `want_fd` が真なのは `sendmsg` のときである。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
unsafe fn read_msghdr(
    msg: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    want_fd: bool,
) -> Result<ParsedMsg, i64> {
    // SAFETY: 呼び出し元契約による。
    let Some(slice) =
        (unsafe { validate_user_range(page_table_root, direct_map, msg, MSGHDR_LEN as u64) })
    else {
        return Err(EFAULT);
    };
    let mut hdr = [0u8; MSGHDR_LEN];
    // SAFETY: `slice` は検証済みで 56 バイト。
    if unsafe { copy_from_user(&mut hdr, &slice) } != MSGHDR_LEN {
        return Err(EFAULT);
    }
    let Msghdr {
        name,
        namelen,
        iov,
        iovlen,
        control,
        controllen,
    } = parse_msghdr(&hdr);
    // **受け付ける形を絞る（`ADR-0065`）。** **一覧は `ADR-0065` の「`msghdr` の絞った範囲」に
    // 在る。** **`sendmsg` の `msg_name` は NULL だけ**（繋がったストリームは宛先を持たない）。
    if want_fd && name != 0 {
        return Err(EINVAL);
    }
    // **`recvmsg` は `msg_name` の置き場を受ける**（2026-10-26。送り手の名前を書き戻す）。**置き場があって長さが負なら
    // `-EINVAL`**——Linux の `__copy_msghdr` と同じで、置き場が NULL なら長さは見ない。
    if name != 0 && namelen < 0 {
        return Err(EINVAL);
    }
    // **`msg_iovlen` は 1 だけ**（散らばり集めは持たない）。
    //
    // 破壊テスト (`ADR-0065`, socket-msghdr-ignores-iovlen): これを見ない。**iovlen が 2 でも受けて
    // 1 本目だけ送る**——**`sockc` の badmsg が `-EINVAL` を得られず、送ったバイト数が返る。**
    #[cfg(not(feature = "socket-msghdr-ignores-iovlen"))]
    if iovlen != 1 {
        return Err(EINVAL);
    }
    // **iovec を読む（16 バイト）。**
    // SAFETY: 呼び出し元契約による。
    let Some(iov_slice) =
        (unsafe { validate_user_range(page_table_root, direct_map, iov, IOVEC_LEN as u64) })
    else {
        return Err(EFAULT);
    };
    let mut iovbuf = [0u8; IOVEC_LEN];
    // SAFETY: 検証済み 16 バイト。
    if unsafe { copy_from_user(&mut iovbuf, &iov_slice) } != IOVEC_LEN {
        return Err(EFAULT);
    }
    let Iovec {
        base: iov_base,
        len: iov_len,
    } = parse_iovec(&iovbuf);

    let mut control_fd = None;
    if want_fd && control != 0 && controllen >= CMSG_ONE_FD_LEN as u64 {
        // **cmsghdr を読む（16 バイト）＋ fd（4 バイト）。**
        // SAFETY: 呼び出し元契約による。
        let Some(cmsg_slice) = (unsafe {
            validate_user_range(page_table_root, direct_map, control, CMSG_ONE_FD_LEN as u64)
        }) else {
            return Err(EFAULT);
        };
        let mut cbuf = [0u8; CMSG_ONE_FD_LEN];
        // SAFETY: 検証済み 20 バイト。
        if unsafe { copy_from_user(&mut cbuf, &cmsg_slice) } != CMSG_ONE_FD_LEN {
            return Err(EFAULT);
        }
        let cmsg = parse_cmsg_one_fd(&cbuf);
        if cmsg.level != SOL_SOCKET || cmsg.kind != SCM_RIGHTS {
            return Err(EINVAL);
        }
        control_fd = Some(cmsg.fd as u64);
    }
    Ok(ParsedMsg {
        name,
        namelen,
        iov_base,
        iov_len,
        control,
        controllen,
        control_fd,
    })
}

/// [`SYS_SENDMSG`] の本体。**iov のバイトをソケットへ書き、`SCM_RIGHTS` の fd を相手へ渡す。**
///
/// # 待たない形（2026-10-19）
///
/// **待たない印か `MSG_DONTWAIT` があり、相手の輪に空きが無ければ、fd を渡さずに `-EAGAIN` を返す。** 待つ形は fd を先に
/// 渡してから書くので、待たない形でもそのままにすると、バイトの無い fd だけが相手に残る（呼び手は `-EAGAIN` を見て
/// 送り直すので、同じ fd を 2 回渡すことになる）。空きを見てから渡すまで BKL を放さないので、間に埋まることは無い。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn sendmsg_from_ring3(
    fd: u64,
    msg: u64,
    flags: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    let (conn, side, nonblocking) = match socket_stream_of(fd) {
        Ok(stream) => stream,
        Err(errno) => return errno,
    };
    let dont_wait = match msg_flags_dont_wait(flags, "sendmsg", fd) {
        Ok(dont_wait) => dont_wait,
        Err(errno) => return errno,
    };
    let wait = socket_call_waits(nonblocking, dont_wait);
    // SAFETY: 呼び出し元契約による。
    let parsed = match unsafe { read_msghdr(msg, page_table_root, direct_map, true) } {
        Ok(parsed) => parsed,
        Err(errno) => return (-errno) as u64,
    };
    // **待たないなら、空きを見てから fd を渡す**（上の doc）。
    // 破壊テスト (2026-10-19, eagain-passes-fd-test): 空きを見ずに fd を渡す。**満ちたソケットへの待たない `sendmsg` が
    // fd を相手の待ち行列へ置いてから `-EAGAIN` を返し、受ける側が満ちたバイトと一緒に fd を受ける。**
    if !cfg!(feature = "eagain-passes-fd-test")
        && !wait
        && !crate::socket::writable_or_gone(conn, side)
    {
        return (-EAGAIN) as u64;
    }
    // **fd を先に渡す**——**`SCM_RIGHTS`。共有メモリかパイプの端の fd を相手の待ち行列へ**（パイプの端は 2026-11-04 から）。
    // **置けたら、渡す途中のものとして数を 1 つ足す**（`crate::vfs::CarriedFd` の doc。書き端なら、読み手の EOF を遅らせる）。
    let mut queued = None;
    if let Some(passed_fd) = parsed.control_fd {
        let carried = match carried_fd_of(passed_fd) {
            Ok(carried) => carried,
            Err(errno) => return errno,
        };
        if !crate::socket::queue_fd(conn, side, carried) {
            return (-EAGAIN) as u64;
        }
        // **足せないことは起きない**（`CarriedFd::hold` の doc）。起きたら、名前のある行を出して続ける（止めない）。
        if !carried.hold() {
            report_carried_fd_not_held(passed_fd, carried);
        }
        queued = Some(carried);
    }
    // **iov のバイトを書く**（ソケットの書きと同じ経路）。
    // SAFETY: 呼び出し元契約による。
    let written = unsafe {
        write_to_socket(
            StreamEnd { conn, side, wait },
            parsed.iov_base,
            parsed.iov_len,
            page_table_root,
            direct_map,
            bkl,
        )
    };
    // **書けなかったら、置いた fd を取り戻して数を戻す**（2026-12-15。Linux の `scm_destroy`）。以前は、相手が閉じた接続へ
    // パイプの書き端を送ると `-EPIPE` なのに書き端が待ち行列に残り、読み手が EOF を見なかった。受け手が既に取っていれば
    // （書けなかったのだから、普通は取れない）、取り戻さない。
    //
    // 破壊テスト（eagain-passes-fd-test）のビルドは、取り戻さない。上の「空きを見てから渡す」を外した、直す前（2026-10-19
    // より前）の形を作るためで、取り戻すと `-EAGAIN` の fd も相手に残らず、その形が作れない。
    if let Some(carried) = queued {
        if (written as i64) < 0 && !cfg!(feature = "eagain-passes-fd-test") {
            if crate::socket::unqueue_fd(conn, side, carried) {
                carried.release();
            }
        } else if matches!(carried, crate::vfs::CarriedFd::Shm { .. }) {
            crate::shm::note_fd_sent();
        }
    }
    written
}

/// [`SYS_RECVMSG`] の本体。**ソケットのバイトを iov へ、渡された fd を自分の表へ。**
///
/// **待たない印か `MSG_DONTWAIT` があり、読めるもの（データか EOF）が無ければ、fd も取らずに `-EAGAIN` を返す**
/// （2026-10-19）。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
#[inline(never)]
unsafe fn recvmsg_from_ring3(
    fd: u64,
    msg: u64,
    flags: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    let (conn, side, nonblocking) = match socket_stream_of(fd) {
        Ok(stream) => stream,
        Err(errno) => return errno,
    };
    let dont_wait = match msg_flags_dont_wait(flags, "recvmsg", fd) {
        Ok(dont_wait) => dont_wait,
        Err(errno) => return errno,
    };
    let wait = socket_call_waits(nonblocking, dont_wait);
    // SAFETY: 呼び出し元契約による。
    let parsed = match unsafe { read_msghdr(msg, page_table_root, direct_map, false) } {
        Ok(parsed) => parsed,
        Err(errno) => return (-errno) as u64,
    };
    // **読めるようになるまで待ってから、渡された fd を取る**（2026-09-23）。
    //
    // **入口で取ると、受け手が先に待っていた回に取りこぼす**——**待つ間は BKL を放すので、その間に
    // 送り手が「fd を置く→データを書く」を済ませ、起きた後はデータだけを返していた**（`--full` で
    // 1 度落ちた。`docs/troubleshooting.md` の 2026-09-23 の項）。**送り手は fd を先に置くので、
    // データが読めるなら fd は既に置かれている。**
    //
    // 破壊テスト (2026-09-23, socket-recvmsg-takes-fd-first): 待たずに取る（直す前の形）。**受け手が先に
    // 待つスクリプト（`sockc shmlate`）で fd が届かず、`shm-ok` が返らない。**
    #[cfg(not(feature = "socket-recvmsg-takes-fd-first"))]
    if wait {
        if wait_until_readable(conn, side, bkl) == Woke::ProcessEnded {
            return (-EINTR) as u64;
        }
    } else if !crate::socket::readable_or_gone(conn, side) {
        return (-EAGAIN) as u64;
    }
    // **バイトを先に読む**（2026-12-15）。読めなければ（置き場が書けない `-EFAULT` など）、渡された fd は取らずに待ち行列に
    // 残し、次の `recvmsg` で受け取れるようにする（Linux は、バイトをコピーできなければ `unix_detach_fds` の前で抜ける）。以前は
    // fd を先に表へ据え、`-EFAULT` を返していたので、fd は呼び手に知られないまま表に残った。読みは、上で読めるまで待った
    // 後なので待たない。送り手は fd を先に置くので、読めたバイトに付く fd は既に置かれている。
    //
    // 破壊テスト（socket-recvmsg-takes-fd-first）のビルドだけは、直す前の形のまま、読む前に取る（待たずに取るので、まだ
    // 置かれていない fd を取りこぼす形を作る）。
    #[cfg(feature = "socket-recvmsg-takes-fd-first")]
    let taken_before_reading = crate::socket::take_fd(conn, side);
    // SAFETY: 呼び出し元契約による。
    let read = unsafe {
        read_from_socket(
            StreamEnd { conn, side, wait },
            parsed.iov_base,
            parsed.iov_len,
            page_table_root,
            direct_map,
            bkl,
        )
    };
    if (read as i64) < 0 {
        #[cfg(feature = "socket-recvmsg-takes-fd-first")]
        if let Some(carried) = taken_before_reading {
            carried.release();
        }
        return read;
    }
    #[cfg(feature = "socket-recvmsg-takes-fd-first")]
    let taken = taken_before_reading;
    #[cfg(not(feature = "socket-recvmsg-takes-fd-first"))]
    let taken = crate::socket::take_fd(conn, side);
    // **渡された fd が在れば、自分の表へ据え、cmsghdr を書く。**
    //
    // **補助データの置き場が足りなければ、fd を捨てて `MSG_CTRUNC` を立て、バイトは返す**（2026-10-26。Linux の
    // `scm_detach_fds`。置き場が NULL か、20 バイトに足りないか、書けないとき。fd の表が埋まっているときも同じで、下で見る）。
    // 2026-10-25 までは `-EMSGSIZE` を返し、据えた fd は表に残っていた。
    let mut truncated = false;
    let mut controllen_used = 0;
    if let Some(carried) = taken {
        let room = match scm_one_fd_room(parsed.control, parsed.controllen) {
            // SAFETY: 呼び出し元契約による。
            Some(used) => unsafe {
                validate_user_range_for_write(
                    page_table_root,
                    direct_map,
                    parsed.control,
                    CMSG_ONE_FD_LEN as u64,
                )
            }
            .map(|cslice| (cslice, used)),
            None => None,
        };
        if let Some((cslice, used)) = room {
            // **`MSG_CMSG_CLOEXEC` なら、受け取った fd に `FD_CLOEXEC` の印を立てる**（2026-10-20）。
            let inserted = crate::vfs::with_current_files(|files| {
                files.insert_with_cloexec(carried.into_file(), flags & MSG_CMSG_CLOEXEC != 0)
            });
            // **表が埋まっていれば、fd を捨てて `MSG_CTRUNC` を立て、バイトは返す**（2026-10-27。Linux の `scm_detach_fds` は、
            // fd を据えられなければ `cmsghdr` を書かずに `MSG_CTRUNC` を立てる）。2026-10-26 までは `-EMFILE` を返し、バイトは
            // ソケットに残っていた。
            match inserted {
                Ok(new_fd) => {
                    // **cmsghdr（cmsg_len=20, level=SOL_SOCKET, type=SCM_RIGHTS）＋ fd を書く。**
                    let cbuf = cmsg_one_fd_bytes(&CmsgOneFd {
                        level: SOL_SOCKET,
                        kind: SCM_RIGHTS,
                        fd: new_fd as u32,
                    });
                    // SAFETY: 検証済み 20 バイト。
                    unsafe { copy_to_user(&cslice, 0, &cbuf) };
                    controllen_used = used;
                    if matches!(carried, crate::vfs::CarriedFd::Shm { .. }) {
                        crate::shm::note_fd_received();
                    }
                }
                Err(_) => {
                    carried.release();
                    truncated = true;
                }
            }
        } else {
            carried.release();
            truncated = true;
        }
    }
    // **読めたら、`msghdr` の欄を書き戻す**（2026-10-26。読めなければ、どの欄も書かない。Linux の `____sys_recvmsg`）。
    let written = RecvmsgWriteBack {
        msg_flags: (flags & MSG_CMSG_CLOEXEC) | if truncated { MSG_CTRUNC } else { 0 },
        controllen_used,
    };
    // SAFETY: 呼び出し元契約による。
    match unsafe {
        write_back_recvmsg(
            msg,
            &parsed,
            conn,
            side,
            written,
            page_table_root,
            direct_map,
        )
    } {
        Ok(()) => read,
        Err(errno) => (-errno) as u64,
    }
}

/// `recvmsg` が `msghdr` へ書き戻す値のうち、fd を受けたときに決まるもの。
#[derive(Clone, Copy)]
struct RecvmsgWriteBack {
    /// `msg_flags` に書く値（渡された `MSG_CMSG_CLOEXEC` と、fd を捨てたときの `MSG_CTRUNC`）。
    msg_flags: u64,
    /// 補助データに使った長さ（`msg_controllen` に書く。fd を受けなければ 0）。
    controllen_used: u64,
}

/// `recvmsg` が読めた後に、`msghdr` の欄を書き戻す（2026-10-26）。**Linux の `____sys_recvmsg` と同じ順である。**
///
/// 1. `msg_name` が NULL でなければ、`msg_namelen` に送り手の名前の長さを書き、名前を置き場の長さまで書く（`move_addr_to_user`）。
///    送り手が名前を持たなければ（繋いだ側から受けたとき）、長さは 0 で、置き場は書かない。
/// 2. `msg_flags` に、渡された `MSG_CMSG_CLOEXEC` と、fd を捨てたときの `MSG_CTRUNC` を書く（呼び手が組む）。渡した値は残さない。
/// 3. `msg_controllen` に、補助データに使った長さを書く。fd を受けなければ 0 である。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
unsafe fn write_back_recvmsg(
    msg: u64,
    parsed: &ParsedMsg,
    conn: u8,
    side: crate::socket::Side,
    written: RecvmsgWriteBack,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> Result<(), i64> {
    // SAFETY: 呼び出し元契約による。
    let Some(mslice) = (unsafe {
        validate_user_range_for_write(page_table_root, direct_map, msg, MSGHDR_LEN as u64)
    }) else {
        return Err(EFAULT);
    };
    if parsed.name != 0 {
        let mut name = [0u8; crate::socket::NAME_MAX];
        let (addr, addr_len) = match crate::socket::sender_name(conn, side, &mut name) {
            Some(len) => sockaddr_un_bytes(AF_UNIX as u16, &name[..len]),
            None => ([0u8; SOCKADDR_UN_LEN as usize], 0),
        };
        // SAFETY: 検証済みの 56 バイトの内側（`msg_namelen` は 8 から 4 バイト）。
        unsafe {
            copy_to_user(
                &mslice,
                MSGHDR_NAMELEN as u64,
                &(addr_len as i32).to_le_bytes(),
            )
        };
        // **書くのは置き場の長さまで**（`read_msghdr` が 0 以上を確かめた）。**長さは切り詰める前のものを書く。**
        let copy_len = addr_len.min(parsed.namelen as usize);
        if copy_len > 0 {
            // SAFETY: 呼び出し元契約による。
            let Some(nslice) = (unsafe {
                validate_user_range_for_write(
                    page_table_root,
                    direct_map,
                    parsed.name,
                    copy_len as u64,
                )
            }) else {
                return Err(EFAULT);
            };
            // SAFETY: 検証済み `copy_len` バイト。
            unsafe { copy_to_user(&nslice, 0, &addr[..copy_len]) };
        }
    }
    // SAFETY: 検証済みの 56 バイトの内側（`msg_flags` は 48 から 4 バイト、`msg_controllen` は 40 から 8 バイト）。
    unsafe {
        copy_to_user(
            &mslice,
            MSGHDR_FLAGS as u64,
            &(written.msg_flags as u32).to_le_bytes(),
        );
        copy_to_user(
            &mslice,
            MSGHDR_CONTROLLEN as u64,
            &written.controllen_used.to_le_bytes(),
        );
    }
    Ok(())
}

/// [`SYS_SPAWN_DETACHED`] の本体。**引数のコピーは [`spawn_from_ring3`] と同じ形である。**
///
/// # 子が Ring 3 へ入るか終わるまで戻らない
///
/// **フレームアロケータの貸し出しは大域に 1 つである**（`docs/wayland-inventory.md` の #4）。
/// **戻ってすぐシェルが右を `spawn` すると、左の読み込みと重なって `AllocatorUnavailable` に
/// なる。** **`concurrent-test` が「1 本を Ring 3 へ入れてから次を起こす」で避けたのと同じ順序を、
/// 入口の中で守る。** **待ちは `Wait` を使わず、譲るの繰り返しである**——**`Wait::ChildStarted` を
/// 作れば起こす側も作れる（子が入った時点で起こす）が、待つ長さが読み込み 1 回ぶん
/// （ティックの桁）なので足さない。** **待ったティック数は計測に出す**
/// （[`detached_entry_wait_ticks_max`]）。**上限は置かない**——**読み込みは必ず成功か失敗で終わる。**
///
/// **見つからなければ同期で `-ENOENT` を返す**（起動する前に探す。`crate::userland::probe_program`）
/// ——**シェルの `PATH` の輪が次の要素へ進める。**
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
unsafe fn spawn_detached_from_ring3(
    path: u64,
    argv: u64,
    envp: u64,
    flags: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // **スレッドを持つプロセスと、スレッドのタスクからは断る**（M3a。2026-10-14。[`spawn_refused_for_threads`]）。
    if let Some(refused) = spawn_refused_for_threads(SYS_SPAWN_DETACHED) {
        return refused;
    }
    if flags & !(DETACHED_STDOUT_TO_PIPE | DETACHED_STDIN_FROM_PIPE) != 0 {
        return (-EINVAL) as u64;
    }
    let mut buf = [0u8; PATH_MAX];
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let len = match unsafe { copy_user_path(&mut buf, path, page_table_root, direct_map) } {
        Ok(len) => len,
        Err(errno) => return (-errno) as u64,
    };
    let mut argv_bytes = [0u8; MAX_ARGV_BYTES];
    // SAFETY: 同上。
    let (argv_count, argv_used) = match unsafe {
        copy_user_string_array(
            &mut argv_bytes,
            argv,
            crate::userland::MAX_ARGV,
            page_table_root,
            direct_map,
        )
    } {
        Ok(pair) => pair,
        Err(errno) => return (-errno) as u64,
    };
    let mut envp_bytes = [0u8; MAX_ENVP_BYTES];
    // SAFETY: 同上。
    let (envp_count, envp_used) = match unsafe {
        copy_user_string_array(
            &mut envp_bytes,
            envp,
            crate::userland::MAX_ENVP,
            page_table_root,
            direct_map,
        )
    } {
        Ok(pair) => pair,
        Err(errno) => return (-errno) as u64,
    };

    // **起動する前に探す。** **無ければ同期で `-ENOENT`**（シェルの `PATH` の輪が次へ進む）。
    if let Err(error) = crate::userland::probe_program(&buf[..len]) {
        return (-errno_for_spawn(error)) as u64;
    }

    let stdout_pipe = if flags & DETACHED_STDOUT_TO_PIPE != 0 {
        match crate::pipe::create(true) {
            Some(pipe) => Some(pipe),
            None => return (-EBUSY) as u64,
        }
    } else {
        None
    };

    // **fd 0 を前の段の読み端にする**（2026-12-01。パイプラインの真ん中の段）。前の段の `DETACHED_STDOUT_TO_PIPE` が、
    // 呼び手のスロットに読み端を予約してある。**書き端を作った後に取る**——取れなければ、作った書き端を片づけて `-EINVAL`。
    let caller_slot = crate::arch::x86_64::current_excursion_slot();
    // 破壊テスト (2026-12-12, pipe-middle-stdin-dropped-test): DETACHED_STDIN_FROM_PIPE を見ない。真ん中の段の fd 0 がつながらない。
    let stdin_pipe = if flags & DETACHED_STDIN_FROM_PIPE != 0
        && !cfg!(feature = "pipe-middle-stdin-dropped-test")
    {
        // **覗いてから取る**——予約を取れなかったときに、控えを失わない（`spawn_with_piped_stdin_from_ring3` と同じ順）。
        let claimed = crate::userland::peek_pending_stdin(caller_slot)
            .filter(|pipe| crate::pipe::claim_reserved_reader(*pipe));
        if claimed.is_some() {
            let _ = crate::userland::take_pending_stdin(caller_slot);
        } else {
            if let Some(pipe) = stdout_pipe {
                crate::pipe::drop_reservation(pipe);
                crate::pipe::close_write_end(pipe);
            }
            return (-EINVAL) as u64;
        }
        claimed
    } else {
        None
    };

    let started = crate::userland::start_detached(
        &buf[..len],
        &argv_bytes[..argv_used],
        argv_count,
        Some((&envp_bytes[..envp_used], envp_count)),
        stdin_pipe,
        stdout_pipe,
    );
    let handle = match started {
        Ok(handle) => handle,
        Err(refusal) => {
            // **起動できなかった**（回収されていない子が居る・空いたスロットが無い）。**作ったパイプを
            // 片づける**——**書き端と予約の両方を返す。** **取った読み端は閉じる**——**前の段の書き手が `-EPIPE` で戻れる**
            // （2026-12-01）。
            if let Some(pipe) = stdout_pipe {
                crate::pipe::drop_reservation(pipe);
                crate::pipe::close_write_end(pipe);
            }
            if let Some(pipe) = stdin_pipe {
                crate::pipe::close_read_end(pipe);
            }
            // **ほかのプログラムが待っていない子が枠を埋めているときは `-EBUSY`**（2026-12-13）。シェルが「段が多すぎる」と
            // 取り違えないように、理由を分ける（`crate::task::SlotRefusal`）。
            return match refusal {
                crate::task::SlotRefusal::Busy => (-EAGAIN) as u64,
                crate::task::SlotRefusal::NotWaitedFor => (-EBUSY) as u64,
            };
        }
    };
    if let Some(pipe) = stdout_pipe {
        crate::userland::set_pending_stdin(caller_slot, pipe);
    }
    DETACHED_STARTS.fetch_add(1, Ordering::Relaxed);

    // **子が Ring 3 へ入るか終わるまで戻らない**（この関数の doc）。
    //
    // 破壊テスト (`ADR-0063` の (b3), spawn-detached-returns-early): **入場を待たず、1 度だけ譲って
    // 戻る。** **左が読み込みに入った直後にシェルへ戻し、左の読み込み（`load_user_program`。
    // 同じ破壊テストが貸し出しを持ったまま 2 ティック空回りする）の最中に右を `spawn` させる**——
    // **右が `AllocatorUnavailable` で起動できない。** **「機会を作る」形である**——**待たない
    // だけでは、右の `spawn` は左が走り出す前（μs）に終わり、21 本の `|` で 1 度も重ならなかった。**
    // **右の読み込みに空回りを置く形は誤りだった**——**システムコールの中は BKL を解いても IF=0 の
    // ままで、ティックを見られずに永久に空回りした**（実測。`docs/troubleshooting.md`）。
    #[cfg(feature = "spawn-detached-returns-early")]
    {
        drop(bkl.take());
        crate::task::yield_now();
        // 確かめ (2026-10-12, allocator-held-past-the-wait-limit-test): **左の読み込みが貸し出しを取るまで譲ってから戻る**
        // （上限 1,000 回）。1 度譲るだけでは、右の `spawn` が左より先に借りることがあり、左が長く持つ間に右が借りに来る
        // 形にならなかった（実測）。
        #[cfg(feature = "allocator-held-past-the-wait-limit-test")]
        for _ in 0..1_000 {
            if !crate::frame_allocator::lending_counts().2 {
                break;
            }
            crate::task::yield_now();
        }
        *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
    }
    #[cfg(not(feature = "spawn-detached-returns-early"))]
    {
        let since = crate::arch::x86_64::timer_ticks();
        drop(bkl.take());
        // **起こした 1 本（ハンドルのスロットのタスク）を待つ**（2026-11-30。以前は切り離しが 1 本だった）。
        //
        // **ハンドルからスロットが引けないことは無い**——ハンドルを作るのは `start_ring3_task` だけで、作る前に
        // `is_detached_slot` で確かめたスロットを下の 8 ビットに入れる（`ring3_task_handle`）。`slot_of_handle` は同じ
        // `is_detached_slot` で見るので、必ず `Some` になる。外れたら、待たずに先へ進むと子が Ring 3 へ入る前に右を起こして
        // しまうので、黙って飛ばさずに止める（Halt and Dump）。
        let slot = crate::task::slot_of_handle(handle)
            .expect("start_ring3_task builds every handle with a detached slot");
        while !(crate::task::ring3_task_in_excursion(slot)
            || crate::task::ring3_task_finished(slot))
        {
            crate::task::yield_now();
        }
        *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
        let waited = crate::arch::x86_64::timer_ticks().saturating_sub(since);
        DETACHED_ENTRY_WAIT_TICKS_MAX.fetch_max(waited, Ordering::Relaxed);
    }
    handle
}

/// [`SYS_SPAWN_WITH_PIPED_STDIN`] の本体。**予約が無ければ `-EINVAL`。**
///
/// **予約の消費は探した後である**——**`PATH` の輪が `-ENOENT` で次へ進む間、予約は残る。**
///
/// **予約を見るのは、アロケータを借りた後である**（2026-10-12。`ADR-0084`）。借りられずに眠ると BKL を手放すので、眠る前に
/// 読んだ予約は、起きたときには古いかもしれない（[`borrow_allocator`] の決まり）。以前は予約を最初に見ていた。**上限まで待って
/// 借りられなければ `-EAGAIN` を返し、予約は消費しない**——使われなかった予約は、シェルの `wait_child` が消す。
///
/// # 安全性
///
/// 呼び出し元契約により `page_table_root` / `direct_map` は有効。
unsafe fn spawn_with_piped_stdin_from_ring3(
    path: u64,
    argv: u64,
    envp: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // **スレッドを持つプロセスと、スレッドのタスクからは断る**（M3a。2026-10-14。[`spawn_refused_for_threads`]）。
    if let Some(refused) = spawn_refused_for_threads(SYS_SPAWN_WITH_PIPED_STDIN) {
        return refused;
    }
    let slot = crate::arch::x86_64::current_excursion_slot();
    let mut buf = [0u8; PATH_MAX];
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let len = match unsafe { copy_user_path(&mut buf, path, page_table_root, direct_map) } {
        Ok(len) => len,
        Err(errno) => return (-errno) as u64,
    };
    if let Err(error) = crate::userland::probe_program(&buf[..len]) {
        return (-errno_for_spawn(error)) as u64;
    }
    let mut argv_bytes = [0u8; MAX_ARGV_BYTES];
    // SAFETY: 同上。
    let (argv_count, argv_used) = match unsafe {
        copy_user_string_array(
            &mut argv_bytes,
            argv,
            crate::userland::MAX_ARGV,
            page_table_root,
            direct_map,
        )
    } {
        Ok(pair) => pair,
        Err(errno) => return (-errno) as u64,
    };
    let mut envp_bytes = [0u8; MAX_ENVP_BYTES];
    // SAFETY: 同上。
    let (envp_count, envp_used) = match unsafe {
        copy_user_string_array(
            &mut envp_bytes,
            envp,
            crate::userland::MAX_ENVP,
            page_table_root,
            direct_map,
        )
    } {
        Ok(pair) => pair,
        Err(errno) => return (-errno) as u64,
    };

    // **引数だけの確かめが済んだので、アロケータを借りる**（2026-10-12。`ADR-0084`）。借りられなければ 1 ティックずつ眠って
    // 待つ。**予約と記録は、まだ読んでいない。**
    let Some(loan) = borrow_allocator_for_spawn(bkl) else {
        return (-EAGAIN) as u64;
    };
    let Some(pipe) = crate::userland::peek_pending_stdin(slot) else {
        return (-EINVAL) as u64;
    };

    // **ここで予約を消費する。** **探した後なので、`-ENOENT` の輪では消費されない。**
    let _ = crate::userland::take_pending_stdin(slot);
    if !crate::pipe::claim_reserved_reader(pipe) {
        return (-EINVAL) as u64;
    }
    crate::userland::set_inherit_stdin(slot, pipe);

    drop(bkl.take());
    let result = crate::userland::spawn_with_loan(
        &buf[..len],
        &argv_bytes[..argv_used],
        argv_count,
        Some((&envp_bytes[..envp_used], envp_count)),
        loan,
    );
    *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));

    // **消費されなかったら（読み込みの前に失敗した）、読み端を返す**——**左が `-EPIPE` で戻れる。**
    if let Some(unused) = crate::userland::take_inherit_stdin(slot) {
        crate::pipe::close_read_end(unused);
    }

    match result {
        Ok(outcome) => spawn_status(&outcome),
        Err(error) => (-errno_for_spawn(error)) as u64,
    }
}

/// [`SYS_WAIT_CHILD`] の本体。
///
/// **使われなかった読み手の予約は、ここで消す**——**右が見つからなかったとき、左が満杯で
/// 永久に待つのを防ぐ**（`crate::pipe::drop_reservation`）。
fn wait_child_from_ring3(handle: u64, bkl: &mut Option<crate::bkl::BklGuard>) -> u64 {
    // **使われなかった予約を消す**（この関数の doc）。
    //
    // 破壊テスト (`ADR-0063` の (b3), wait-child-keeps-reservation): 消さない。**右が見つからなかった
    // 回の後、予約が残ってパイプが空かない。** パイプが 1 本だった間は次の `|` が `-EBUSY` になったが、8 本にした後
    // （2026-11-04）は次の `|` が別のパイプで通るので、判定「a missing right side did not hang」（予約を消した数が 0）で落ちる。
    #[cfg(not(feature = "wait-child-keeps-reservation"))]
    if let Some(pipe) =
        crate::userland::take_pending_stdin(crate::arch::x86_64::current_excursion_slot())
    {
        crate::pipe::drop_reservation(pipe);
    }
    drop(bkl.take());
    // **プロセスの終わりの印を見て抜ける**（2026-12-13。ZEIKOS-357）。Ctrl+C がこのプロセスへ届くと、印を立てて起こす
    // （[`deliver_interrupt_to_waiting_child`]）。抜けたら `-EINTR` を返し、システムコールの出口が印を見て終わらせる——
    // ほかの待ち（[`sleep_released`]）と同じ形である。子は回収しないので、親が終わった後に回収される
    // （`crate::task::forget_children_of`）。
    let status = crate::userland::wait_for_ring3_task_or_leave(handle, || {
        left_at_process_end(crate::task::WaitSet::single(crate::task::Wait::Child {
            handle,
        }))
    });
    *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
    match status {
        // **起動できなかった子は `u64::MAX` で記録されている**（`run_detached_request`）。
        // **`-errno` の範囲と紛れない値にする**——**`-EIO` へマップする。**
        crate::userland::ChildStatus::Ended(u64::MAX) => (-EIO) as u64,
        crate::userland::ChildStatus::Ended(bits) => bits,
        crate::userland::ChildStatus::NoSuchChild => (-ECHILD) as u64,
        crate::userland::ChildStatus::Left => (-EINTR) as u64,
    }
}

/// [`SYS_SPAWN`] の本体（S11-5）。**BKL を解いてから子を走らせる。**
///
/// # なぜ [`dispatch`] ではなくここに在るのか
///
/// **BKL を解く必要があり、ガードは [`syscall_entry`] のローカルだからである。**
/// [`SYS_EXIT`] が「戻らない」を戻り値で表せずにあちらへ在るのと、置き場所の
/// 理由は同じである（**あちらは制御が戻らないから、こちらはロックを手放すから**）。
///
/// # BKL を解く理由（`ADR-0023` §1）
///
/// **`ADR-0023` §1 の定義は「カーネル入口で取り、ユーザー空間（Ring 3）へ戻るときに
/// 離す」である。** 現在の実装は S4 の Addendum が置いた等価物——
/// 「入口で取り、**その入口から戻るとき**に離す」——で、**Ring 3 が定常的に無い間は
/// 2 つが一致していた。**
///
/// **`spawn` は初めて 2 つが食い違う場所である。** 入口からはまだ戻らないが、
/// Ring 3 へは降りる。**Addendum 自身が「Ring 3 が定常状態になった段（S9 以降）で
/// §1 の字面が改めて成立する」と書いており、ここがその場所である。**
///
/// **保持したまま降りると 2 つの形で壊れる。実測ではなく構造で言える。**
///
/// - **子のシステムコール**が [`syscall_entry`] へ入り、**同じコアが BKL を
///   取り直す。** `bkl::acquire` は再帰取得を検出して停止する
/// - **Ring 3 は `RFLAGS = 0x202`（IF=1）で走る**ので、タイマが動いている段階では
///   `irq_entry` が同じことをする。**`ADR-0023` の Addendum §4 の不変条件
///   「BKL を保持する区間 = IF=0 の区間」に、保持したままの降下は直接反する**
///
/// # 解く区間はどこか
///
/// **パスをコピーし終えてから解く。** ユーザーメモリへ触るのは [`copy_user_path`] だけで、
/// **あれは「検証と読みが実質アトミック」であることに依っている**（[`copy_from_user`] の
/// TOCTOU の注記）。**その区間は BKL の内側に残す。**
///
/// **マッピングも破棄も BKL の外で走る。** これは新しい形ではない——**起動時の
/// `load_user_program` は最初から BKL を保持せずにマップしている**（`kernel_main` は
/// ガードを持たない）。**`crate::userland::load_user_program` はそのまま呼べる**
/// ——中で破棄のために自分で BKL を取るので、**保持したまま入ると、そこで
/// 再帰取得になる。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
/// `bkl` が、いま保持している BKL のガードであること。
unsafe fn spawn_from_ring3(
    path: u64,
    argv: u64,
    envp: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // **スレッドを持つプロセスと、スレッドのタスクからは断る**（M3a。2026-10-14。[`spawn_refused_for_threads`]）。
    if let Some(refused) = spawn_refused_for_threads(SYS_SPAWN) {
        return refused;
    }
    // **パスと `argv` をコピーする。BKL を保持したままである。**
    // **ユーザーメモリへ触るのはここだけで、区間ごと BKL の内側に残す**
    // （`copy_from_user` の TOCTOU の注記）。
    let mut buf = [0u8; PATH_MAX];
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let len = match unsafe { copy_user_path(&mut buf, path, page_table_root, direct_map) } {
        Ok(len) => len,
        Err(errno) => return (-errno) as u64,
    };
    let mut argv_bytes = [0u8; MAX_ARGV_BYTES];
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let (argv_count, argv_used) = match unsafe {
        copy_user_string_array(
            &mut argv_bytes,
            argv,
            crate::userland::MAX_ARGV,
            page_table_root,
            direct_map,
        )
    } {
        Ok(pair) => pair,
        Err(errno) => return (-errno) as u64,
    };

    // **`envp` も同じ形でコピーする（f-2。`ADR-0053` の Decision 2）。**
    //
    // **NULL は `-EFAULT` である**——`argv` と同じ規則を使う。**「環境が無い」は
    // 空の配列（先頭が NULL）で表す。** **新しい規則を作らない。**
    let mut envp_bytes = [0u8; MAX_ENVP_BYTES];
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let (envp_count, envp_used) = match unsafe {
        copy_user_string_array(
            &mut envp_bytes,
            envp,
            crate::userland::MAX_ENVP,
            page_table_root,
            direct_map,
        )
    } {
        Ok(pair) => pair,
        Err(errno) => return (-errno) as u64,
    };

    // **引数だけの確かめが済んだので、アロケータを借りる**（2026-10-12。`ADR-0084`）。借りられなければ 1 ティックずつ眠って
    // 待ち、上限まで待っても借りられなければ `-EAGAIN`。**借りたまま `spawn` → 読み込みへ渡す。**
    let Some(loan) = borrow_allocator_for_spawn(bkl) else {
        return (-EAGAIN) as u64;
    };

    // **ここで解く。** 取り直すのは子が終わってからである。
    drop(bkl.take());
    let result = crate::userland::spawn_with_loan(
        &buf[..len],
        &argv_bytes[..argv_used],
        argv_count,
        Some((&envp_bytes[..envp_used], envp_count)),
        loan,
    );
    *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));

    match result {
        Ok(outcome) => spawn_status(&outcome),
        Err(error) => {
            // 破壊テスト (S11-5, spawn-eagain-as-enosys): 深さで断ったことを
            // `-ENOSYS` として返す。**どちらも「できない」を意味するので、
            // 雑に見ると同じに見える。** `-ENOSYS` は「その番号は無い」で、
            // `-EAGAIN` は「その番号は在るが、今は受け付けられない」である。
            // **上限が効いていることを主張しているのは後者だけである。**
            #[cfg(feature = "spawn-eagain-as-enosys")]
            if matches!(error, crate::userland::SpawnError::TooDeep) {
                return (-ENOSYS) as u64;
            }
            (-errno_for_spawn(error)) as u64
        }
    }
}

/// `zeikos_syscall_common` から `extern "sysv64"` で呼ばれる。**[`SYS_EXIT`] 以外は戻る。**
///
/// # exit は出口を通らない（S9-b-3-1）
///
/// [`SYS_EXIT`] を受けたときだけ、`ring3::leave_user_mode`（longjmp）で
/// `ring3::run_excursion` の呼び出し元へ帰る。**この関数の末尾を通らない。**
///
/// **したがって BKL の解放を `Drop` に任せられない。** longjmp は `Drop` を
/// 走らせないので、**取ったまま出て二度と解かれない。** 分岐の中で明示的に
/// `drop` する。**BKL を取る入口に、出口を通らない経路ができたのはここが初めて
/// である**（`bkl.rs` の [`crate::bkl::NON_ACQUIRING_ENTRIES`] の隣の注記）。
///
/// 番号と 6 引数を読み（[`crate::abi::linux::x86_64::read_request`]）、記録し、ディスパッチして、
/// 戻り値を書き戻し（[`crate::abi::linux::x86_64::write_return`]）、復元経路が使う RSP を返す。M5-f-1 は切り替え
/// ないので入場時の `IrqContext` 先頭をそのまま返す（`irq_entry` の no-switch と
/// 同じ）。
///
/// **出力しない。** 例外・IRQ ハンドラと同じく、ここでは共有状態の更新だけを行う。
/// 観測は畳んで戻った後にカーネルが記録越しに行う。
///
/// # Safety
///
/// `context` はスタブが積んだ有効な [`IrqContext`] を指していること。
/// `sp_at_call` はスタブが `call` 直前に読んだ RSP であること。
///
/// **呼ぶのは asm のスタブだけである**（`sym` で指す）。**`unsafe fn` にしたのは、中の生ポインタの読みがこの前提に
/// 乗っているからである**（2026-10-03。前提を doc だけで持たず、型で表す）。**`extern "sysv64"` は、asm から呼ぶ関数の
/// 呼び出し規約を言語の決まりで固定するためである**（`irq_entry`・`exception_entry` と同じ。2026-10-03 まで Rust の ABI の
/// ままで、2 つの整数の引数と整数の戻り値ではたまたま同じ機械語になっていた——実測で、変える前後の逆アセンブルが一致した）。
pub(crate) unsafe extern "sysv64" fn syscall_entry(
    context: *mut IrqContext,
    sp_at_call: u64,
) -> u64 {
    // **方向フラグを何より先に見る（2026-09-24）。** `crate::arch::x86_64::idt::check_direction_flag` の doc。
    // **何を読むかは `arch` が決める**（`IrqContext` のメソッドが読む。ベクタを共通の側に出さない。`ADR-0072` の 3。
    // 9e-2）。
    // SAFETY: スタブが直前に積んだ有効な IrqContext を指す。読み取りのみ。**共有の参照は、この文の中だけの一時の値で、
    // 文が終わると消える**——メソッドは RFLAGS とベクタの 2 つを値として読むだけで、参照を残さない。**この文の間に、
    // 同じ文脈へ可変の参照を作る経路も、生のポインタを通して書く経路も無い**（可変の参照 `ctx` を作るのは、この文の
    // 後、BKL を取った後である。どちらの入口からでも IF=0 で入るので（`int 0x80` は割り込みゲート、`syscall` 命令は
    // SFMASK）、この CPU で割り込みは入らない。文脈はこのタスクの入口のスタックに在るので、ほかの CPU は触らない）。
    unsafe { &*context }.check_direction_flag(crate::arch::x86_64::EntryPath::Syscall);

    // **BKL を取る（S4-b-2）。** どちらの入口からでも入場時点で IF=0 だが（`int 0x80` は割り込みゲート、`syscall` 命令は
    // SFMASK。`crate::arch::x86_64::system_call_entry`）、BKL の保持区間であることを型で表すためにガードを取る。
    //
    // **`Option` にしてあるのは、出口以外で手放す経路が 2 つあるからである**
    // ——[`SYS_EXIT`]（longjmp で出ていくので `Drop` が走らない）と
    // [`SYS_SPAWN`]（Ring 3 へ降りている間は保持しない。`ADR-0023` §1）。
    // **破壊テスト（B-d）**——**カーネルへ入った時点で FP の状態を塗る。**
    // **`ADR-0058` の Decision 2（カーネルは FP を壊さない）の反証である。**
    //
    // **割り込みの入口にも同じものが在る**（`idt::irq_entry`）。**2 つとも要る**
    // ——**こちらは「必ず入る」側**（描画の途中で `malloc` が `brk` を呼ぶ）、
    // **あちらは「レジスタが生きているところへ入る」側**である。
    #[cfg(feature = "fp-clobber-on-kernel-entry-test")]
    crate::arch::x86_64::clobber_fp_state_on_kernel_entry();

    let mut bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));

    // カーネルへ入ったので「今 Ring 3 にいる」を降ろす（S8-b）。Ring 3 へ返る直前で
    // 立て直す。降ろす前の値を記録しておき、往復の検証で突き合わせる（Ring 3 から
    // 来たのなら真のはず）。
    // **今のタスクのシステムコール側の状態を 1 回だけ引く（W1-c-3）。** **引く箇所ごとに
    // `state()` を呼ぶと、`dev` では呼んだ箇所の数だけ一時値がフレームを広げた**（実測。この関数のフレームが
    // 408 から 616 バイトになった）。
    let state = state();
    state.in_ring3_at_entry.store(
        crate::arch::x86_64::note_kernel_entry_from_user(),
        Ordering::SeqCst,
    );

    // SAFETY: スタブが直前に積んだ有効な IrqContext を指す。読み書きともこの
    // フレームに限る。
    let ctx = unsafe { &mut *context };

    // 既存の境界計算が syscall 経路でも正しいことの裏取り（IRQ と同じ検査。ベクタは `arch` が文脈から読む。9e-2）。
    ctx.check_stack_alignment(sp_at_call, "syscall");

    // **どの入口から来たかを数える**（2026-10-04。`int 0x80` か、`syscall` 命令か）。見分けるのは `arch` である
    // （フレームの目印を、共通の側に出さない）。**ここから先は、どちらの入口でも同じ道を通る。**
    ctx.note_system_call_entrance(sp_at_call);

    // 番号と 6 つの引数を、Linux のレジスタの形で読む（`abi`）。**書き戻しの前に読む。** **読んだ結果はコピーし直さずに
    // 使う**——最適化しないビルドでは、コピーし直した分だけこの関数のスタックが増える（`hello` の遠征のスタックで見た）。
    let request = crate::abi::linux::x86_64::read_request(ctx);

    state.invocation_count.fetch_add(1, Ordering::SeqCst);
    state.last_number.store(request.number, Ordering::SeqCst);
    for (slot, value) in state.last_args.iter().zip(request.args.iter()) {
        slot.store(*value, Ordering::SeqCst);
    }
    // **池のスレッドのタスクの入口は記録しない**（M3a の 3-1b。2026-10-14）。この欄はスロットに 1 つで、主スレッドの入口が
    // 遠征のスタック（RSP0）に載ったことを `spawn` の行が読む。スレッドの入口は自分のカーネルスタックに載るので、書くと
    // 「最後に入ったのがどちらか」で行が変わる（ティックの位置で揺れた）。スレッドの入口がそのスタックに載ったことは、
    // 刈り取りの行の使った量（`thread: … reaped; it used …`。0 なら範囲の外）が見る。
    if crate::task::current_thread_index().is_none() {
        state.handler_sp.store(sp_at_call, Ordering::SeqCst);
    }

    // ポインタ検証のため、稼働中テーブルの PML4 物理と登録 direct map を用意する。
    let direct_map = common::addr::direct_map();
    // SAFETY: CR3 を読んで現在のテーブルを構築するだけ（読み取り）。IF=0 の単一文脈。
    let page_table_root =
        unsafe { crate::arch::x86_64::ActivePageTable::current(direct_map) }.root();

    // **池のスレッドのタスクの `exit`（60）は、ここで終わる**（M3a。2026-10-14。`ADR-0085` の決定 3）。**`dispatch` の
    // 終了の印は使わない**——印は「プロセスを終わらせる」もので、スレッドの `exit` はそのスレッドだけを終える。
    // 戻らない（切り替えで出る。[`exit_thread_from_ring3`] の「捨てる枠」の節）。
    if request.number == SYS_EXIT {
        if let Some(index) = crate::task::current_thread_index() {
            // SAFETY: Ring 3 からこのシステムコールで入った文脈で、今のタスクは池のタスクである。page_table_root /
            // direct_map は稼働中テーブルのもの。`bkl` はいま保持しているガードである。
            unsafe {
                exit_thread_from_ring3(
                    index,
                    request.args[0],
                    page_table_root,
                    direct_map,
                    &mut bkl,
                )
            }
        }
    }

    // **[`SYS_SPAWN`] だけは、この関数が持つ。** BKL を解いてから入る必要があり、
    // ガードはここのローカルである（[`spawn_from_ring3`]）。
    //
    // **入口でも印を見る**（M3a の 3-1b。2026-10-14）。別のスレッドがプロセスを終わらせた後に入ったなら、何も実行しない
    // （Linux も次のカーネルへの入口で止める）——池のスレッドのタスクならそのスレッドだけを終え、主スレッドなら下の分岐で
    // 出る。**実行してから見る形では、主スレッドの `join` の `futex` が「起こす者が居ない」と判定されて 137 で上書きした**
    // （実測。ティックでスレッドが先に走って `exit_group` を打った後、主スレッドが `join` に入った回）。
    // 破壊テスト (M3a の 3-2, syscall-entry-ignores-process-end-test): 入口では印を見ない。`m3a-exit-group-spin-rust` の
    // 主スレッドの `join` の `futex` が行き詰まりと判定され、137 で上書きする（3-1b で踏んだ形）。
    #[cfg(not(feature = "user-exit-ignored"))]
    let exited_at_entry = state.process_exited.load(Ordering::SeqCst)
        && !cfg!(feature = "syscall-entry-ignores-process-end-test");
    #[cfg(feature = "user-exit-ignored")]
    let exited_at_entry = false;
    if exited_at_entry && crate::task::current_thread_index().is_some() {
        end_thread_after_process_exit(request.number, &mut bkl);
    }

    // SAFETY: page_table_root / direct_map は稼働中テーブルのもので、walk の契約を満たす。
    let ret = if exited_at_entry {
        0
    } else if request.number == SYS_CLONE {
        // **[`SYS_CLONE`] もこの関数が持つ**——親の文脈をコピーする（[`clone_from_ring3`]）。
        // SAFETY: 同上。`ctx` は Ring 3 からこのシステムコールで入った文脈で、BKL の内側である。
        unsafe { clone_from_ring3(ctx, &request.args, page_table_root, direct_map) }
    } else if request.number == SYS_SPAWN {
        // SAFETY: 同上。`bkl` はいま保持しているガードである。
        unsafe {
            spawn_from_ring3(
                request.args[0],
                request.args[1],
                request.args[2],
                page_table_root,
                direct_map,
                &mut bkl,
            )
        }
    } else if request.number == SYS_SPAWN_DETACHED {
        // **`spawn_from_ring3` と同じ理由で `dispatch` の外に置く**——**コピーのフレーム（2.3 KiB）を
        // `dispatch` のフレームに乗せない。**
        // SAFETY: 同上。
        unsafe {
            spawn_detached_from_ring3(
                request.args[0],
                request.args[1],
                request.args[2],
                request.args[3],
                page_table_root,
                direct_map,
                &mut bkl,
            )
        }
    } else if request.number == SYS_SPAWN_WITH_PIPED_STDIN {
        // SAFETY: 同上。
        unsafe {
            spawn_with_piped_stdin_from_ring3(
                request.args[0],
                request.args[1],
                request.args[2],
                page_table_root,
                direct_map,
                &mut bkl,
            )
        }
    } else if request.number == SYS_WAIT_CHILD {
        wait_child_from_ring3(request.args[0], &mut bkl)
    } else {
        // SAFETY: page_table_root / direct_map は稼働中テーブルのもので、walk の契約を満たす。
        unsafe {
            dispatch(
                request.number,
                &request.args,
                page_table_root,
                direct_map,
                &mut bkl,
            )
        }
    };

    // **プロセスを終わらせる呼び出しは、Ring 3 へ返らない。** `exit` と `exit_group`（2026-10-06 に足した。スレッドが
    // 無い間は同じ）と、`futex` の待つ場面（起こす者が居ないので終わらせる。`dispatch` が終了の印を立てる）である。
    // **見るのは番号ではなく、終了の印である**——どの経路でも、印が立っていれば返らない。**入口で立っていた印も
    // ここで見る**（上の `exited_at_entry`。実行せずにここへ来る）。
    //
    // 破壊テスト (S9-b-3-1, user-exit-ignored): 終了させずに Ring 3 へ返す。プロセスは
    // `exit` の直後に置いた `ud2` へ落ち、ベクタ 6 の例外による終了処理として現れる。
    #[cfg(not(feature = "user-exit-ignored"))]
    if state.process_exited.load(Ordering::SeqCst) {
        // **池のスレッドのタスクからは、印を主スレッドへ残して、そのスレッドだけを終える**（M3a の 3-1b。
        // [`end_thread_after_process_exit`]）。印をこの呼び出しが立てたのなら、同じスロットの待っているタスクを起こすのもここ
        // である（立てた側は `process_end_setter` で見る）。
        if crate::task::current_thread_index().is_some() {
            end_thread_after_process_exit(request.number, &mut bkl);
        }
        // **BKL は自分で解く。** 下の `leave_user_mode` は longjmp で、`Drop` を
        // 走らせない。**取ったまま戻ると、二度と解かれない。**
        //
        // 破壊テスト (S9-b-3-1, user-exit-keep-bkl): 解かずに戻る。次に BKL を取る者
        // （空間を破棄する側）が、同じコアの再取得として検出する。
        #[cfg(not(feature = "user-exit-keep-bkl"))]
        drop(bkl.take());
        // SAFETY: Ring 3 からシステムコールで入った文脈で、RECOVERY は `ring3::run_excursion` が保存済みである。
        // BKL は上で解いてある。**入口は 2 つあるが、どちらでもここは同じ形である**（2026-10-12 に `syscall` 命令の側を
        // 書き足した）——`int 0x80` は CPU が TSS の RSP0 へ切り替えて IF=0 で入り、`syscall` 命令はスタブが同じ RSP0 を
        // 読んで切り替え、SFMASK で IF=0 にして入る（`crate::arch::x86_64::system_call_entry`）。どちらも `swapgs` を
        // 使わず、同じ共通の経路（`zeikos_syscall_common`）からここへ来るので、`leave_user_mode` が捨てるスタックの中身も、
        // 戻る先の状態も、入口に依らない。
        unsafe { crate::arch::x86_64::leave_user_mode() }
    }

    // **`/dev/fb0` のバックバッファを、間隔が過ぎていれば画面へ転送する**（2026-10-07。`ADR-0083`）。システムコールの戻りは、
    // 割り込みの外で BKL を持つ所である。**アイドルの定常ループにも同じ 1 行が在る**（眠っているプロセスのため）。
    crate::console::present_deferred_if_due(
        crate::arch::x86_64::monotonic_ticks(),
        FB0_PRESENT_INTERVAL_TICKS,
    );

    // 戻り値を、Linux のレジスタの形で書き戻す（`abi`）。
    crate::abi::linux::x86_64::write_return(ctx, ret);

    // **戻り先が、ユーザーの範囲の正準なアドレスであることを確かめる**（2026-10-04）。**違えば、戻らずにそのプロセスを
    // 終わらせる。** 正準でないアドレスへ戻ろうとすると、出口の `iretq` がカーネルの中で例外を起こし、カーネルが止まる。
    // **今は、戻り先を書き換える経路が無いので、ここへは来ない**——`syscall` 命令は、命令の次のアドレスを戻り先にする
    // ので、ユーザーのアドレスの上限いっぱいに命令を置けるようになると当たる。シグナルから戻る経路でも、同じ確かめを通す。
    // 試しの形 (2026-10-04, syscall-return-noncanonical-test): 戻り先を、正準でないアドレスに書き換える（`arch`）。
    #[cfg(feature = "syscall-return-noncanonical-test")]
    ctx.corrupt_return_address_for_the_test();
    if !ctx.returns_to_user_address() {
        // **BKL は自分で解く**（下は longjmp で、`Drop` を走らせない。`exit` と同じ形）。
        drop(bkl.take());
        // SAFETY: Ring 3 からシステムコールで入った文脈で、遠征の中である。BKL は上で解いた。
        unsafe { crate::arch::x86_64::refuse_system_call_return(ctx, sp_at_call) }
    }

    // Ring 3 へ返る（stub の復元経路が iretq する）。立て直す（S8-b）。
    // 立て直してから実際に iretq するまでは Ring 0 なのに真だが、例外による終了処理の判定は
    // CS.RPL=0 を弾くので届かない（ring3.rs の IN_RING3 の doc）。
    crate::arch::x86_64::note_return_to_user();

    // M5-f-1 は切り替えない。入場時の IrqContext 先頭を返す。
    context as u64
}

/// `read(0)` が待った回数（W2-c-2 の計測）。
static KEYBOARD_WAITS: AtomicU64 = AtomicU64::new(0);

/// 起こされたが読めなかった回数（W2-c-2 の計測）。**空振りの起床である。**
///
/// **0 でなくてよい**——**離鍵のように、積まれてもバイトにならない合図が在る**（`ADR-0061`）。
static EMPTY_WAKES: AtomicU64 = AtomicU64::new(0);

/// 安全網に当たった回数（W2-c-2）。**止めない。数えるだけである。**
///
/// **本番でも 0 でないことがある**——**人が席を外せば当たる。** **だから判定に使わない**
/// （`ADR-0061`。時間の判定を避ける）。**計測の行に出すだけである。**
static SLOW_WAITS: AtomicU64 = AtomicU64::new(0);

/// 安全網の上限（W2-c-2。`ADR-0061`）。**6,000 ティック = 60 秒**（100Hz。実測の
/// `pit::TARGET_FREQUENCY_HZ`）。
///
/// # 止めない
///
/// **当たっても待ち直す。** **本番のキー待ちに「止まる上限」を置くと、人が席を外しただけで
/// 落ちる。** **「上限の無い待ちを書かない」は道具と検査の規律である**（`CLAUDE.md`）。
///
/// # これは主たる検出ではない
///
/// **起こす経路が壊れたことは、関係で見る**——**`keyboard::pushed_without_waking` が、
/// 待っている者が居たのに起こさなかった回数を数える。** **1 回目の打鍵で出るので、
/// 時間を待つ必要が無い。** **こちらは念のための網である。**
// 破壊テスト `read-never-waits` では待たないので、上限も待つ関数も読まれない。
#[cfg_attr(feature = "read-never-waits", allow(dead_code))]
const SLOW_WAIT_TICKS: u64 = 6_000;

/// `read(0)` が待った回数（W2-c-2）。
pub fn keyboard_waits() -> u64 {
    KEYBOARD_WAITS.load(Ordering::Relaxed)
}

/// 起こされたが読めなかった回数（W2-c-2）。
pub fn empty_wakes() -> u64 {
    EMPTY_WAKES.load(Ordering::Relaxed)
}

/// 安全網に当たった回数（W2-c-2）。**判定には使わない**（計測である）。
pub fn slow_waits() -> u64 {
    SLOW_WAITS.load(Ordering::Relaxed)
}

// **「セッションの回数」を返す関数は置かない（W2-c-2 で測って消した）。**
//
// **一度置いたが、間違った量を返していた**——**`invocation_count` はスロットの記録で、
// `spawn` が子の後に親のものへ戻す。** **`init` がシェルの後に読むと、シェルが走る前の
// 残りが出る**（実測で 76 と出た。同じ回のシェルの実数は 2,969 である）。
//
// **判定が読むべき数は、既に在る行が持っている**——**`spawn: /bin/zash ended ... after N
// syscall(s)` は、親のものへ戻す前に読んでいる。** **新しい計測を足さず、あの行を読む。**

/// 端末のバイトが来るまで待つ（W2-c-2。`ADR-0061`）。**起こされたら `true` を返す。**
///
/// **前景を失っていたら `false` を返す**——**呼び出し側は `-EBADF` を返す。**
/// **待ち続けない**（前景を持たない者は読めない。決定 1）。
///
/// # ウィンドウは構造で閉じている
///
/// **呼ばれるのは IF=0 の文脈である**（`int 0x80` は割り込みゲートが、`syscall` 命令は SFMASK が IF を落とす。
/// `crate::arch::x86_64::system_call_entry`）。**BKL を解いても
/// IF は戻らない**（`EntryInterruptGuard` は保存した RFLAGS が IF=1 のときだけ戻す。実測）
/// ——**だから「欄を `Waiting` にしてから譲る」までに合図は入らない。**
///
/// # BKL を解いてから譲る
///
/// **`ADR-0036` の「保持したまま眠らない・待たない」に従う。** **起きたら取り直す。**
// 破壊テスト `read-never-waits` では呼ばれない（あちらは `-EAGAIN` を返して空回りする）。
#[cfg_attr(feature = "read-never-waits", allow(dead_code))]
fn wait_for_keyboard(bkl: &mut Option<crate::bkl::BklGuard>) -> KeyboardWait {
    KEYBOARD_WAITS.fetch_add(1, Ordering::Relaxed);
    let since = crate::arch::x86_64::timer_ticks();

    // **欄を `Waiting` にし、BKL を解いて譲る。** **ここは IF=0 で、まだ BKL を持っている。** `pick_next` は待っている者を
    // 飛ばし、走れる者が居なければ BSP 用アイドルへ落ちる（W2-c-1 で置いた）。**起こされるまで戻らず、起きたら BKL を
    // 取り直してから戻る**（[`sleep_released`]）。
    if sleep_released(
        crate::task::WaitSet::single(crate::task::Wait::Keyboard),
        bkl,
    ) == Woke::ProcessEnded
    {
        return KeyboardWait::ProcessEnded;
    }

    // **安全網（`ADR-0061`）。止めない。数えるだけである。**
    //
    // **行を出さない形にした（W2-c-2）。** **`syscall.rs` にシリアルポートは無く、開けると
    // 直接シリアルの許可リストに項目が増える**（`xtask` の `DIRECT_SERIAL_PORT_ALLOWLIST`）。
    // **報せる先は既存の計測の行でよい**——**`init` がセッションの後に出す行がこの数を読む。**
    // **そもそも主たる検出は関係のほうである**（`keyboard::pushed_without_waking`）。
    let waited = crate::arch::x86_64::timer_ticks().saturating_sub(since);
    if waited > SLOW_WAIT_TICKS {
        SLOW_WAITS.fetch_add(1, Ordering::Relaxed);
    }

    // **前景を持っていなければ、もう読めない。**
    if crate::input::foreground_is_claimed() {
        KeyboardWait::Again
    } else {
        KeyboardWait::ForegroundLost
    }
}

/// [`wait_for_keyboard`] から戻った理由（2026-10-20 に `bool` から分けた）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(feature = "read-never-waits", allow(dead_code))]
enum KeyboardWait {
    /// 起こされた。もう 1 度読みを試す。
    Again,
    /// 待っている間に前景を失った。もう読めない（`-EBADF`）。
    ForegroundLost,
    /// プロセスを終わらせる印が立った（`-EINTR`。[`sleep_released`]）。
    ProcessEnded,
}

/// [`sys_read`] が、読めるものが無いときに待ってよいか（2026-12-13）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Waiting {
    /// fd の種類と、待たない印（`O_NONBLOCK`）のとおりにする。`read` はいつもこれである。
    Allowed,
    /// 待つ種類の fd でも待たず、`-EAGAIN` を返す。`readv` が、何か読めた後の置き場を読むときに使う。
    Never,
}

/// `read(fd, buf, count)` の本体（S10-b）。
///
/// # `i_size` の手前で止まる
///
/// **返すのは要求された長さではなく、実際にコピーした長さである。**
/// 残り（`i_size` - 位置）より多くはコピーせず、**末尾に達していれば 0 を返す**
/// （Linux と同じ EOF の表し方）。
///
/// # 線2 がここでも当たる
///
/// - **位置 + 長さ**——`count` は Ring 3 から来るので `u64::MAX` でもよい。
///   **残りとの `min` を先に取る**ので、加算そのものが起きない
/// - **`i_size` - 位置**——[`crate::vfs::File`] が位置を `i_size` で飽和させて
///   いるので桁借りしない。**あちらの不変条件をここが使っている**
/// - **ブロック内のオフセット**——`pos % block_size` はブロック長未満で、
///   `block.len()` との差は飽和引き算で出す
///
/// # 借りたバイト列からコピーする
///
/// `common::ext2::Ext2::file_block` が返すのは**イメージを借りたバイト列**である。
/// **位置から必要な範囲を切り出してコピーする**ので、カーネル側に中継のバッファは要らない。
///
/// # 待たない読み
///
/// **`waiting` が [`Waiting::Never`] なら、待つ種類の fd（パイプ・eventfd・timerfd・ソケット・入力・端末）でも待たず、読めるものが
/// 無ければ `-EAGAIN` を返す**（2026-12-13）。`readv` が 2 本目より後の置き場を読むときに使う（[`vectored_from_ring3`]）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_read(
    fd: u64,
    buf: u64,
    count: u64,
    waiting: Waiting,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // **溜まっている描画を送る（ADR-0047）。**
    //
    // **ここが「Ring 3 が入力を待つ側へ回る直前」である。** **返す値が入力でも
    // `-EAGAIN` でも掃く**——**溜まっていなければ `flush` は何もしない**ので、
    // `-EAGAIN` で空回りし続ける形でも費用は増えない。
    //
    // **BKL を解いてから呼ぶ**（`crate::console::flush_foreground` の doc。
    // **全面転送は 5.05M サイクル掛かる**——実測）。
    //
    // **端末でない fd でも掃く。** **判定に使うのは「読む側へ回った」ことだけで、
    // どの fd から読むかではない**——**ファイルを読む前に画面が古いままである
    // 理由も無い。**
    //
    // 破壊テスト (PERF-a, read-skip-flush-test): ここで送らない。**溜めたまま
    // 入力を待つ**ので、**画面が古いまま止まる**——**次に誰かが送るまで
    // 出ない。** **画面を読む判定が軒並み落ちる。**
    #[cfg(not(feature = "read-skip-flush-test"))]
    if crate::console::foreground_installed() {
        drop(bkl.take());
        crate::console::flush_foreground();
        *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
    }

    // **パイプの読み端（`ADR-0063` の (b3)）。** **表の中身で分岐する**（端末と同じ形）。
    let pipe_read = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(|file| file.pipe_read_parts())
    });
    if let Some((pipe, nonblocking)) = pipe_read {
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        return unsafe {
            read_from_pipe(
                pipe,
                nonblocking || waiting == Waiting::Never,
                buf,
                count,
                page_table_root,
                direct_map,
                bkl,
            )
        };
    }

    // **eventfd**（2026-10-19）。
    let eventfd = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(crate::vfs::File::eventfd_parts)
    });
    if let Some((id, nonblocking)) = eventfd {
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        return unsafe {
            read_eventfd(
                id,
                nonblocking || waiting == Waiting::Never,
                buf,
                count,
                page_table_root,
                direct_map,
                bkl,
            )
        };
    }

    // **epoll は読めない**（2026-10-19。Linux と同じく `-EINVAL`）。
    if crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(crate::vfs::File::epoll_id)
    })
    .is_some()
    {
        return (-EINVAL) as u64;
    }

    // **timerfd**（2026-10-19）。
    let timerfd = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(crate::vfs::File::timerfd_parts)
    });
    if let Some((id, nonblocking)) = timerfd {
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        return unsafe {
            read_timerfd(
                id,
                nonblocking || waiting == Waiting::Never,
                buf,
                count,
                page_table_root,
                direct_map,
                bkl,
            )
        };
    }

    // **ソケット（`ADR-0064`）。** **繋がっていなければ `-ENOTCONN`。** **待たない印が立っていれば待たない**（2026-10-19）。
    let socket = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(|file| Some((file.socket_state()?, file.socket_nonblocking()?)))
    });
    match socket {
        Some((crate::vfs::SocketState::Stream { conn, side }, nonblocking)) => {
            let wait = socket_call_waits(nonblocking || waiting == Waiting::Never, false);
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            return unsafe {
                read_from_socket(
                    StreamEnd { conn, side, wait },
                    buf,
                    count,
                    page_table_root,
                    direct_map,
                    bkl,
                )
            };
        }
        Some(_) => return (-ENOTCONN) as u64,
        None => {}
    }

    // **入力の生イベントの fd（Y-a。`ADR-0066`）。** **表の中身で分岐する**——**端末（inode が
    // None）と同じ枝へ落ちる前に分ける。** **`read` は `struct input_event` を返す。**
    let is_input = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .map(|file| file.is_input())
            .unwrap_or(false)
    });
    if is_input {
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        return unsafe { read_input_events(buf, count, waiting, page_table_root, direct_map, bkl) };
    }
    // **画面の fd は読めない（`ADR-0066` の Y-c）。** **入力 fd と同じで inode が None なので、
    // 分けないと端末の枝へ落ちて打鍵を読んでしまう。** **Linux の fbdev は `read` でピクセルを返すが、
    // 合わせなかった**——**ピクセルは `mmap` で読める**ので、2 つ目の道を持たない。
    let is_screen = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .map(|file| file.is_screen())
            .unwrap_or(false)
    });
    if is_screen {
        return (-EINVAL) as u64;
    }
    // **パイプの書き端と memfd を、下の端末の枝へ落とさない**（2026-11-30）。どちらも inode を持たないので、以前はここを
    // 通り過ぎて端末の枝へ入り、打鍵を読みに行っていた（`-EAGAIN`）。パイプの書き端は Linux と同じく `-EBADF`、memfd は
    // 位置から読む。
    //
    // 破壊テスト (2026-11-30, fd-kinds-fall-through-test): 分けない（直す前の形）。
    if !cfg!(feature = "fd-kinds-fall-through-test") {
        let other = crate::vfs::with_current_files(|files| {
            files
                .get(fd as usize)
                .ok()
                .map(|file| (file.is_pipe_write_end(), file.shm_parts()))
        });
        match other {
            Some((true, _)) => return (-EBADF) as u64,
            Some((false, Some((shm, offset)))) => {
                // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
                return unsafe {
                    read_from_memfd(fd, shm, offset, buf, count, page_table_root, direct_map)
                };
            }
            _ => {}
        }
    }

    // **表を握る区間を短くする。** ここでは inode と位置のコピーだけを取り、
    // 検証とブロックの読み出しは外で行う（`Locked` は割り込みを禁止する）。
    let opened = crate::vfs::with_current_files(|files| {
        files.get(fd as usize).map(|file| {
            file.inode()
                .map(|inode| (*inode, file.offset(), file.is_writable_file()))
        })
    });
    let (inode, offset, writable) = match opened {
        // **端末である（S11-10）。** リングから取れるだけ取る。
        Ok(None) => {
            // **前景を持っていなければ読めない。** 持ち主は 1 人である
            // （`crate::input` の不変条件）。**遠征の前に取ってある**ので、
            // ここへ来る時点では持っている。
            if !crate::input::foreground_is_claimed() {
                return (-EBADF) as u64;
            }
            if count == 0 {
                return 0;
            }
            let want = count.min(TERMINAL_READ_MAX as u64);
            let mut kbuf = [0u8; TERMINAL_READ_MAX];
            // **溜まっていなければ待つ（W2-c-2。`ADR-0061`）。**
            //
            // **以前は `-EAGAIN` を返し、シェルが `continue` で回していた**
            // ——**1 セッションで 1,377,679 回のシステムコールを出していた**（実測。W2-c-1）。
            //
            // # ウィンドウは構造で閉じている
            //
            // **システムコールの入口はどちらも IF=0 で入るので、ここは IF=0 である**（`int 0x80` は割り込みゲートが、
            // `syscall` 命令は SFMASK が IF を落とす。`crate::arch::x86_64::system_call_entry`）。**BKL を解いても
            // IF は戻らない**（`EntryInterruptGuard` は保存した RFLAGS が IF=1 のときだけ戻す。実測）。
            // **したがって「空だと見てから `Waiting` にする」までに合図は入らない。**
            //
            // # BKL は解いてから譲る
            //
            // **`ADR-0036` の「保持したまま眠らない・待たない」に従う。** **`sys_read` は
            // ガードを引数で受け取っているので、`take()` で落とすだけでよい**——**新しい配管は要らない**
            // （`SYS_SPAWN` と virtio の待ちと同じ踊りである）。
            // **この `read(0)` が既に待ったか（W2-c-2）。** **局所で持つ。**
            //
            // **大域の「誰かが待ったことがあるか」では数えられない**——**それだと、次の
            // `read(0)` の 1 周目（まだ待っていない空振り）を空振りの起床として数えてしまう。**
            // **数えたいのは「起こされたのに読めなかった」であって、「空だった」ではない。**
            // 破壊テスト `read-never-waits` では待たないので、書き換わらない。
            #[cfg_attr(feature = "read-never-waits", allow(unused_mut))]
            let mut waited_once = false;
            let (slice, got) = loop {
                // **書き先は、取り出す直前に、毎回確かめる**（2026-10-22。`read_eventfd` と同じ形）。待つ前に確かめた範囲は、
                // 眠っている間（BKL を放している間）に同じプロセスの別のスレッドが `munmap`・`mprotect` しうる。**確かめ・
                // 取り出し・書きの間は BKL を放さない**ので、この 3 つの間に範囲は変わらない。書けなければ、取らずに `-EFAULT`。
                // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
                let Some(slice) = (unsafe {
                    validate_user_range_for_write(page_table_root, direct_map, buf, want)
                }) else {
                    return (-EFAULT) as u64;
                };
                let got = crate::input::read_bytes(&mut kbuf[..want as usize]);
                if got != 0 {
                    break (slice, got);
                }
                // **起こされたのに読めなかった回数（W2-c-2 の判定 5）。**
                //
                // **離鍵のように、積まれてもバイトにならない合図で起きた回数である。**
                // **0 でなくてよい**（`ADR-0061`）。
                if waited_once {
                    EMPTY_WAKES.fetch_add(1, Ordering::Relaxed);
                }
                // **待つのは、対話の口が据えられている間だけである（W2-c-2 で測って狭めた）。**
                //
                // **`ADR-0061` の決定 1 は「待てるのは前景の持ち主だけ」と書いていたが、それでは
                // 足りなかった**——**`run_loaded_program` はどのプログラムにも前景を取らせるので、
                // 起動シーケンスの `syscall-test` も持ち主である。**
                // **あれは `read(0)` が `-EAGAIN` を返すことを主張している**（失敗コード 51 と 52）
                // ——**打鍵が無いのだから、それが正しい答えである。**
                // **実測で踏んだ**——**無条件に待つ形にしたら、起動がそこで止まり、
                // シェルまで届かなかった**（`docs/troubleshooting.md`）。
                //
                // **コンソールの前景が据えられているのは、`init` がシェルを起動する区間だけである**
                // （`console::install_foreground`）。**そこだけが「誰かが打つ」場所である。**
                //
                // **`readv` の 2 本目より後の置き場も待たない**（2026-12-13。[`Waiting::Never`]）。
                if waiting == Waiting::Never || !crate::console::foreground_installed() {
                    return (-EAGAIN) as u64;
                }
                // **スクリプトが入力を駆動している間も待たない（W2-c-2 で踏んで足した）。**
                //
                // **スクリプトが 0 を返す場面は 3 つある**——**出し切った・休み・作動前**。
                // **どれも「もう入力は無い」であって、`-EAGAIN` がその答えだった**
                // （`crate::input::script_drives_input` の doc）。
                // **待つ形にしたら、誰も打たないので待ちが終わらず、`--full` が上限に
                // 当たった**（実測。スクリプトのグループの 6 項目が落ちた。`docs/troubleshooting.md`）。
                //
                // **待ちを見るのは、本物の打鍵を使う `--shell-test` のグループだけである**
                // （`docs/verification-coverage.md` の「待ちの経路を通る項目」）。
                if crate::input::script_drives_input() {
                    return (-EAGAIN) as u64;
                }
                // 破壊テスト (W2-c-2, read-never-waits): 待たずに `-EAGAIN` を返す。**回して待つ形へ戻る**
                // ——**判定 1（回さずに待つ）が落ちる。**
                #[cfg(feature = "read-never-waits")]
                return (-EAGAIN) as u64;
                #[cfg(not(feature = "read-never-waits"))]
                {
                    match wait_for_keyboard(bkl) {
                        KeyboardWait::Again => {
                            // **次の周で空振りだったら数える**（上の `waited_once`）。
                            waited_once = true;
                            continue;
                        }
                        // **前景を失った**（待っている間に取り上げられた）。**待ち続けない。**
                        KeyboardWait::ForegroundLost => return (-EBADF) as u64,
                        KeyboardWait::ProcessEnded => return (-EINTR) as u64,
                    }
                }
            };
            // SAFETY: `slice` は取り出す直前に確かめた範囲で、確かめてから BKL を放していない。`got` は `want` を越えない。
            let written = unsafe { copy_to_user(&slice, 0, &kbuf[..got]) };
            return written as u64;
        }
        Ok(Some(pair)) => pair,
        Err(e) => return (-errno_for_file_table(e)) as u64,
    };
    // **書きで開いた fd への read は -EBADF である**（zi-c。ADR-0037。
    // 読みで開いた fd への write と対称——fd の向きの取り違えは両方向とも
    // -EBADF）。inode のコピーは open 時点の大きさのままで、切った後の実寸とも
    // 食い違う——**読ませない理由は形（Linux の向きの規約）と実装（古い
    // i_size で読むと切る前の長さを信じる）の両方にある。**
    if writable {
        return (-EBADF) as u64;
    }
    // **ディレクトリは `read` で読めない。** 中身は `getdents64` で返す形である
    // （Linux も同じで、`read(2)` は `EISDIR` を返す）。
    //
    // 破壊テスト (S10-b, eisdir-as-enotdir): 対応表を 1 つ取り違え、`-ENOTDIR` を返す。
    // **どちらも「種別が違う」を意味するので、雑に見ると同じに見える。**
    // Linux は分けている——`read` がディレクトリに当たったら `EISDIR`、
    // パスの途中がディレクトリでなければ `ENOTDIR` である。
    // **syscall-test の検算が食い違いを検出する。**
    if inode.is_directory() {
        #[cfg(not(feature = "syscall-test-eisdir-as-enotdir"))]
        let errno = EISDIR;
        #[cfg(feature = "syscall-test-eisdir-as-enotdir")]
        let errno = ENOTDIR;
        return (-errno) as u64;
    }

    // 線2: 位置は `i_size` を越えない（[`crate::vfs::File`] の不変条件）。
    let want = count.min(inode.size() - offset);
    if want == 0 {
        // 末尾に達しているか、0 バイト要求された。**どちらも 0 である。**
        return 0;
    }
    // **踏み込む前に検証する。** コピーする長さは `want` で確定している。
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) =
        (unsafe { validate_user_range_for_write(page_table_root, direct_map, buf, want) })
    else {
        return (-EFAULT) as u64;
    };

    let fs = match crate::vfs::root_filesystem() {
        Ok(fs) => fs,
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };
    let block_size = u64::from(fs.block_size());

    let mut done = 0u64;
    while done < want {
        let pos = offset + done;
        let Ok(index) = u32::try_from(pos / block_size) else {
            return (-EIO) as u64;
        };
        let within = (pos % block_size) as usize;
        let block = match fs.file_block(inode.ext2(), index) {
            Ok(bytes) => bytes,
            Err(e) => return (-errno_for_ext2(e)) as u64,
        };
        // 線2: 最後のブロックは `i_size` で切られているので、`within` が
        // その長さを越えることがある。**飽和で引く。**
        let available = block.len().saturating_sub(within);
        if available == 0 {
            // 進めない。**`i_size` と実際のブロックが食い違っているイメージである。**
            return (-EIO) as u64;
        }
        let chunk = (want - done).min(available as u64) as usize;
        // SAFETY: slice は検証済み。`done + chunk` は `want` を越えない。
        let written = unsafe { copy_to_user(&slice, done, &block[within..within + chunk]) };
        if written == 0 {
            return (-EFAULT) as u64;
        }
        done += written as u64;
    }

    // **位置を進めるのは、コピーし終えた後である。** 途中で失敗したら進めない
    // （呼び出し側から見て「読めなかったぶんは読めていない」）。
    //
    // 破壊テスト (S10-b, read-no-advance): 位置を進めない。**1 回だけ読むぶんには
    // 正しく見える**——短く読んでから続きを読む検算だけが食い違う。
    #[cfg(not(feature = "syscall-test-read-no-advance"))]
    crate::vfs::with_current_files(|files| {
        if let Ok(file) = files.get_mut(fd as usize) {
            file.advance(done);
        }
    });
    done
}

/// `O_CREAT` の本体（e-5。ADR-0037 の Addendum）。
///
/// # 親と名前へ割る
///
/// **最後の `/` で割る。** `/data/fresh` なら親が `/data`、名前が `fresh` である。
/// **`/` で終わる形と、名前が空の形は断る**（`-EINVAL`）。
///
/// # 既に在る名前はここへ来ない
///
/// **呼ぶ側が `lookup` の `NotFound` でだけ入る。** **`O_EXCL` は受けない**
/// ——**「在ったら失敗する」を要求する利用者がいない**（ADR-0037 の Addendum）。
///
/// # 作った後にもう一度引く
///
/// **`create_file` は inode 番号を返すが、開く側が要るのは [`common::ext2::Inode`]
/// である。** **イメージを書き換えた後に引き直す**ので、**作った結果そのものを見る**
/// ——**書けたつもりで引けない形が、ここで落ちる。**
fn create_and_lookup(path: &[u8]) -> Result<common::ext2::Inode, i64> {
    let (parent, name) = split_parent_and_name(path)?;

    let layout = crate::vfs::root_filesystem()
        .map_err(errno_for_ext2)?
        .layout();
    let dir = crate::vfs::root_filesystem()
        .map_err(errno_for_ext2)?
        .lookup(parent)
        .map_err(errno_for_ext2)?;
    if !dir.is_directory() {
        return Err(ENOTDIR);
    }

    // 破壊テスト (e-5, open-ignore-create-test): O_CREAT を受けても作らない。
    // **戻り値は「無い」のままなので、開く側から見ると受理していないのと
    // 同じである**——**新しいファイルが作れることの判定だけが落ちる。**
    #[cfg(feature = "open-ignore-create-test")]
    return Err(ENOENT);

    #[cfg(not(feature = "open-ignore-create-test"))]
    {
        let created = crate::vfs::with_root_image_mut(|image| {
            common::ext2::create_file(image, &layout, dir.number, name)
        })
        .ok_or(EIO)?;
        created.map_err(errno_for_alloc)?;

        crate::vfs::root_filesystem()
            .map_err(errno_for_ext2)?
            .lookup(path)
            .map_err(errno_for_ext2)
    }
}

/// パスを親と名前へ割る（e-5 で `create_and_lookup` に在ったものを DIR-1b で切り出した）。
///
/// # 最後の `/` で割る
///
/// `/data/fresh` なら親が `/data`、名前が `fresh` である。
/// **`/` で終わる形と、名前が空の形は断る**（`-EINVAL`）。**空のパスは `-ENOENT`**（Linux と同じ。2026-11-02）。
/// **`/` を含まない形の親は `/` である**（2026-11-02。作業ディレクトリはいつも `/`。`ADR-0043` の Addendum）。
/// それまでは、カレントディレクトリが無いので親を決める手段が無いとして断っていた。
///
/// # 3 つが同じ割りを使う
///
/// `O_CREAT` の `open`・`unlink`・`rmdir` である。**同じ規則で割らないと、
/// 作れるが消せない名前が生じうる。**
fn split_parent_and_name(path: &[u8]) -> Result<(&[u8], &[u8]), i64> {
    if path.is_empty() {
        return Err(ENOENT);
    }
    let Some(split) = path.iter().rposition(|byte| *byte == b'/') else {
        return Ok((b"/", path));
    };
    let (parent, name) = path.split_at(split);
    let name = &name[1..];
    if name.is_empty() {
        return Err(EINVAL);
    }
    // **親が `/` だけのときは、そのまま `/` を渡す。**
    let parent: &[u8] = if parent.is_empty() { b"/" } else { parent };
    Ok((parent, name))
}

/// [`common::ext2::AllocError`] を errno へ変換する（e-5）。
///
/// **空きが尽きた形はすべて `-ENOSPC` である**——**inode でもブロックでも
/// ディレクトリの隙間でも、使う側にできることは同じ（消して空ける）である。**
fn errno_for_alloc(error: common::ext2::AllocError) -> i64 {
    use common::ext2::AllocError;
    match error {
        AllocError::Full | AllocError::NoRoomInDirectory => ENOSPC,
        AllocError::NameTaken => EEXIST,
        AllocError::BadName => EINVAL,
        // **その名前は無い**（DIR-1b。`unlink` が使う）。
        AllocError::NoSuchEntry => ENOENT,
        // **ディレクトリだった**（DIR-1b）。**`rm` はこれで「ディレクトリだ」
        // と分かり、`rmdir` を使えと示せる。**
        AllocError::NotARegularFile(_) => EISDIR,
        // **ディレクトリでなかった**（DIR-1c。`rmdir` が通常ファイルを見た）。
        AllocError::NotADirectory(_) => ENOTDIR,
        // **空でなかった**（DIR-1c。Linux も `rmdir` にこれを返す）。
        AllocError::DirectoryNotEmpty(_) => ENOTEMPTY,
        // **イメージの側の食い違いは、使う側の入力では直らない。**
        _ => EIO,
    }
}

/// `brk(addr)` の本体（H-a。ADR-0044）。
///
/// # `brk(0)` は問い合わせである
///
/// **Linux と同じ形にする**——**0 を渡すと、いまの上端が返る。**
/// **別の番号を用意しない**（`sbrk` は libc の側の話である）。
///
/// # 返すのは上端である。失敗しても `-errno` は返さない
///
/// **成功すれば新しい上端を、失敗すれば今の（動かなかった）上端を返す**（2026-10-09。Linux の生の `brk` の syscall と同じ。
/// `brk(2)` の man page の「C library/kernel differences」と、`mm/mmap.c` の `brk` が失敗の道で `mm->brk` を返すこと）。
/// 呼ぶ側は、求めた値と違うことで失敗を知る（musl も、この ZeikOS の libc と `userlib` も、その形で見る）。
/// **以前は `-ENOMEM` を返していた。**
///
/// # 上げればマップする。下げれば外して返す
///
/// **ページ単位で動く。** **要求は 1 バイト単位で受けるが、
/// マップするのはページである**（Linux も同じ）。
///
/// # 上限で断る
///
/// **ヒープの上端（配置ごとに違う。`crate::userland::ProcessLayout` の `heap_limit`）を越えたら、動かさずに今の上端を返す。**
/// **ガードページは置かない**——**スタックの下端そのものが境界なので、
/// 越えなければ衝突しない**（ADR-0044 の決定 4）。
///
/// # 稼働中のページテーブルへマップする
///
/// **遠征の中では CR3 がこのプロセスのものである**
/// （`crate::userland` の `run_loaded_program` が `set_active_page_table_root` してから入る）。
/// **したがって [`crate::arch::x86_64::ActivePageTable::current`] が
/// 指すのはユーザーの表である。** **新しい経路を作らない**（ADR-0044）。
///
/// # 途中で足りなくなったら、全部を巻き戻す
///
/// **この呼び出しでマップした分を外してフレームを返し、マッピングテーブルのヒープの欄も元へ戻して、今の上端を返す**
/// （2026-10-09。Linux の `brk` は全部か何もしないかである）。巻き戻しは外して返すだけで、新しく取らないので、途中で
/// 失敗しない（中間テーブルは残す。破棄が集め、空間の会計にも足してある）。**以前は、マップできた所まで上端を進めて
/// `-ENOMEM` を返していた。**
///
/// # Safety
///
/// `direct_map` が有効で、遠征の中（CR3 がユーザーの表）から呼ばれること。
unsafe fn sys_brk(
    requested: u64,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    use crate::arch::x86_64::ActivePageTable;
    use crate::paging::permissions::PagePermissions;

    let read_heap = || {
        crate::userland::with_current_heap(|heap| {
            (
                heap.is_mapped(),
                heap.break_at(),
                heap.start(),
                heap.limit(),
            )
        })
    };
    // **0 は問い合わせである。** 借りずに答える（読んだらすぐ返すので、眠る前に読んだ値を後で使う形にならない）。
    // **イメージを読む前（ヒープが無い）は、上端は 0 である**——ここへ来るのは異常だが、Linux と同じに `-errno` は返さない。
    if requested == 0 {
        let (mapped, current, _, _) = read_heap();
        return if mapped { current } else { 0 };
    }
    // **ヒープの状態を読む前に借りる**（2026-10-08。[`borrow_allocator`]）。借りられずに眠ると BKL を手放すので、ヒープと
    // マッピングテーブルは、借りて（起きて）から読む。以前は表のヒープの欄を動かした後で借りていて、借りられないと、表の
    // ヒープだけが伸び縮みしたまま失敗を返していた。
    // 借りられずに諦めたときも、今の上端を返す（何も変えていない。読んだらすぐ返す）。
    let Some(mut loan) = borrow_allocator(bkl) else {
        let (mapped, current, _, _) = read_heap();
        return if mapped { current } else { 0 };
    };
    let allocator: &mut crate::frame_allocator::FrameAllocator = &mut loan;
    let (mapped, current, start, limit) = read_heap();
    if !mapped {
        // **イメージを読む前には、上端は 0 である。** ここへ来るのは異常である。
        return 0;
    }
    // **イメージの末尾より下げられない。** **下はイメージとスタックの外である。** 動かさずに今の上端を返す。
    if requested < start || requested > limit {
        return current;
    }

    const PAGE_SIZE: u64 = 4096;
    let want = (requested + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    let have = current.div_ceil(PAGE_SIZE) * PAGE_SIZE;
    if want == have {
        crate::userland::with_current_heap(|heap| heap.set_break(requested));
        return requested;
    }

    // **マッピングテーブルのヒープの欄を、ページをマップする前に動かす**（2026-10-06。`crate::mappings`）。伸ばす先に無名のマッピングが在れば、ここで
    // 断って今の上端を返す（Linux も、`brk` の先が塞がっていれば伸ばせない）。
    if crate::mappings::with_current(|map| map.set_heap_end(start, want)).is_err() {
        return current;
    }
    // SAFETY: 遠征の中なので CR3 はこのプロセスの表である。
    let mut table = unsafe { ActivePageTable::current(direct_map) };
    let attributes = PagePermissions::user_data();

    let mut grown = true;
    if want > have {
        // **伸ばす。** 1 ページずつマップする。
        // **取ったフレームを空間ごとの会計へ足す**（2026-10-03）。**リーフと、境を越えて新しく取った中間表の両方を、
        // 空きフレームの差で数える**（`mmap` と同じ形。失敗して返した分は差に出ない）。**以前は数えておらず、
        // 伸ばしたまま終わるプログラムで、破棄が集めた数が取った数を上回った**（`crate::userland` の
        // `note_post_load_frames` の doc）。
        let free_before = allocator.free_frame_count();
        let mut page = have;
        // この呼び出しで最初にマップしたページ。巻き戻しは、ここから上だけを外す（2026-10-09）。
        let mut first_mapped: Option<u64> = None;
        while page < want {
            // 破壊テスト (brk-skip-shrink-test): 縮めたときに外さなかったリーフの上を、伸ばすときは飛ばす。**壊すのは
            // 「上端だけ下がり、フレームは返らない」の形であって、伸ばし直せないことではない**——縮めて伸ばし直す
            // 検算（`syscall-test` の 67 と 105）を通し、`zi` の「返した数が釣り合う」判定まで届かせる（2026-10-06）。
            // **飛ばすのは、この呼び出しでマップし始める前の、`have` から続く前の部分だけ**（2026-10-09）。外さなかったリーフは、
            // 縮める前の上端までの続いた範囲で、前の部分に在る。マップし始めた後のマップされているページは飛ばさず、`map_4kib` が
            // 断って巻き戻す——巻き戻しが、この呼び出しより前から在ったページを外さないためである。
            if cfg!(feature = "brk-skip-shrink-test")
                && first_mapped.is_none()
                && common::addr::VirtAddr::new(page)
                    .is_some_and(|virt| matches!(table.translate(virt), Ok(Some(_))))
            {
                page += PAGE_SIZE;
                continue;
            }
            let Some(frame) = allocator.allocate_frame() else {
                grown = false;
                break;
            };
            let Some(virt) = common::addr::VirtAddr::new(page) else {
                let _ = allocator.deallocate_frame(frame);
                grown = false;
                break;
            };
            // **中身を 0 にしてからマップする。** **前の住人の中身をユーザーへ渡さない。**
            // SAFETY: いま取ったフレームで、direct map が覆っている。
            unsafe {
                core::ptr::write_bytes(
                    direct_map.phys_to_virt(frame).as_u64() as *mut u8,
                    0,
                    PAGE_SIZE as usize,
                )
            };
            // SAFETY: 稼働中のページテーブルへ、ユーザーの範囲をマップする。
            if unsafe { table.map_4kib(virt, frame, attributes, allocator) }.is_err() {
                let _ = allocator.deallocate_frame(frame);
                grown = false;
                break;
            }
            crate::userland::with_current_heap(|heap| heap.note_taken());
            first_mapped.get_or_insert(page);
            page += PAGE_SIZE;
        }
        if !grown {
            // **全部を巻き戻す**（2026-10-09。doc の「途中で足りなくなったら、全部を巻き戻す」）。この呼び出しでマップした
            // `[first_mapped, page)` を外してフレームを返し（`brk` の会計の返した数にも足す）、表のヒープの欄を元の終わりへ
            // 戻す。`first_mapped` より下は、この呼び出しより前から在ったページ（上の破壊テストが飛ばした前の部分）で、
            // 外さない。縮める向きなので、表の欄はほかのマッピングと重ならない。
            let from = first_mapped.unwrap_or(page);
            let mut back = page;
            while back > from {
                back -= PAGE_SIZE;
                if let Some(virt) = common::addr::VirtAddr::new(back) {
                    // SAFETY: いまこの呼び出しでマップしたページを、稼働中のページテーブルから外し、フレームを返す。
                    if let Ok(unmapped) = unsafe { table.unmap_4kib(virt) } {
                        let _ = allocator.deallocate_frame(unmapped.frame);
                        crate::userland::with_current_heap(|heap| heap.note_given());
                    }
                }
            }
            let _ = crate::mappings::with_current(|map| map.set_heap_end(start, have.max(start)));
        }
        // 空間の会計へ足すのは、巻き戻した後の差（中間テーブルの分だけが残る）。
        let taken = free_before.saturating_sub(allocator.free_frame_count());
        crate::userland::note_post_load_frames(taken as usize);
        if !grown {
            return current;
        }
        crate::userland::with_current_heap(|heap| heap.set_break(requested));
    } else {
        // 破壊テスト (H-a, brk-skip-shrink-test): 下げる要求で外さない。
        // **上端だけ下がり、フレームは返らない。** **`brk(0)` は下がった値を
        // 返すので、使う側からは成功に見える**——**落ちるのは
        // 「伸ばして縮めたら空きフレームの数が元へ戻る」判定だけである。**
        #[cfg(not(feature = "brk-skip-shrink-test"))]
        {
            // **返したリーフの数を、空間ごとの会計から引く**（2026-10-03）。**その場でアロケータへ戻すので、破棄が
            // 集める数には入らない。** **中間表は外さないので引かない**（破棄が集める）。
            let mut returned = 0usize;
            let mut page = have;
            while page > want {
                page -= PAGE_SIZE;
                // **表でヒープのままのページだけを外す**（2026-10-06）。`MAP_FIXED` でヒープの上に置かれた無名のマッピングの
                // ページは、ここでは触らない（そのマッピングのものである）。
                let still_heap = crate::mappings::with_current(|map| {
                    map.find(page)
                        .is_none_or(|m| m.kind == crate::mappings::MappingKind::Heap)
                });
                if !still_heap {
                    continue;
                }
                if let Some(virt) = common::addr::VirtAddr::new(page) {
                    // SAFETY: 稼働中のページテーブルから外し、フレームを返す。
                    if let Ok(page) = unsafe { table.unmap_4kib(virt) } {
                        // **返すのは、外したリーフが指していたフレームである**（`page.frame`）。以前は、外す前の
                        // 項目の値を物理のアドレスとして読んでいて、アドレスより上の位置にビットが立つと、
                        // フレームが返らなかった（2026-10-02 に直した）。
                        let _ = allocator.deallocate_frame(page.frame);
                        crate::userland::with_current_heap(|heap| heap.note_given());
                        returned += 1;
                    }
                }
            }
            crate::userland::note_post_load_frames_returned(returned);
        }
        crate::userland::with_current_heap(|heap| heap.set_break(requested));
    }

    requested
}

/// `lseek(fd, offset, whence)` の本体（DIR-1b）。
///
/// # 部品は S10-b から在り、入口が無かっただけである
///
/// **`crate::vfs::File::seek_to` が最初から在る。** **使う者が居なかったので
/// 入口を置いていなかった**（`docs/foundation-inventory.md` が
/// 「部品は在るが入口が無い」として挙げていた 2 つのうちの 1 つ）。
///
/// **利用者は `/bin/tail` である**（DIR-1b で同じ段階に作った）。
///
/// # `SEEK_SET`・`SEEK_CUR`・`SEEK_END` を受ける
///
/// **`SEEK_CUR` と `SEEK_END` は 2026-10-06 に足した**（[`SEEK_SET`] の doc）。`offset` は符号つきで、結果が負なら
/// `-EINVAL`。**知らない `whence` も `-EINVAL`。**
///
/// # 末尾より先へ跳んでもよい
///
/// **`File::seek_to` が末尾で止める**（`crate::vfs` の
/// 「オフセットはファイルの末尾を越えない」）。**したがって跳んだ先が
/// 末尾より先なら、読み出しは 0 バイトになる。**
/// **穴あきファイルを作る道にはならない**——**書く側は追記しかできない。**
///
/// # 端末には効かない
///
/// **`fd` が端末なら `-ESPIPE` である**（Linux も同じ）。
/// **位置を持たないものに位置を与えない。**
fn sys_lseek(fd: u64, offset: u64, whence: u64) -> u64 {
    if whence != SEEK_SET && whence != SEEK_CUR && whence != SEEK_END {
        return (-EINVAL) as u64;
    }
    crate::vfs::with_current_files(|files| match files.get_mut(fd as usize) {
        Ok(file) => {
            if file.is_terminal() {
                return (-ESPIPE) as u64;
            }
            let from = match whence {
                SEEK_CUR => file.offset(),
                // **memfd の終わりは共有メモリの大きさである**（2026-11-30。`read`・`write` を受けるようにしたときに足した）。
                SEEK_END => match file.shm_parts() {
                    Some((shm, _)) => crate::shm::size_of(shm).unwrap_or(0),
                    None => file.inode().map_or(0, |inode| inode.size()),
                },
                _ => 0,
            };
            let Some(target) = (from as i64).checked_add(offset as i64) else {
                return (-EINVAL) as u64;
            };
            if target < 0 {
                return (-EINVAL) as u64;
            }
            file.seek_to(target as u64);
            file.offset()
        }
        Err(e) => (-errno_for_file_table(e)) as u64,
    })
}

/// `unlink(path)` の本体（DIR-1b）。
///
/// **`common::ext2::unlink_file` が S12-e から在り、入口が無かっただけである。**
/// **利用者は `/bin/rm` である。**
///
/// # 消せるのは通常ファイルだけである
///
/// **`common::ext2::unlink_file` がディレクトリを断る**
/// （`NotARegularFile`）。**`-EISDIR` へ変換する**ので、`rm` は
/// 「ディレクトリだった」と分かる。
///
/// # 開いている fd は気にしない
///
/// **Unix は「消しても、開いている者が閉じるまで中身が生きている」。**
/// **こちらはそうならない**——**inode を即座に返すので、開いたままの fd は
/// 消えた inode を指す。** **同時に走るプロセスが 1 つなので、いまは
/// その形にならない**（`spawn` は同期である）。**`fork` が来たら判断が要る。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_unlink(path: u64, page_table_root: PhysAddr, direct_map: DirectMap) -> u64 {
    let mut buf = [0u8; PATH_MAX];
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let len = match unsafe { copy_user_path(&mut buf, path, page_table_root, direct_map) } {
        Ok(len) => len,
        Err(errno) => return (-errno) as u64,
    };

    let (parent, name) = match split_parent_and_name(&buf[..len]) {
        Ok(split) => split,
        Err(errno) => return (-errno) as u64,
    };

    let layout = match crate::vfs::root_filesystem() {
        Ok(fs) => fs.layout(),
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };
    let dir = match crate::vfs::root_filesystem().and_then(|fs| fs.lookup(parent)) {
        Ok(dir) => dir,
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };
    if !dir.is_directory() {
        return (-ENOTDIR) as u64;
    }

    // 破壊テスト (DIR-1b, unlink-ignore-request-test): 消さずに 0 を返す。
    // **戻り値は成功のままなので、`rm` は何も出力しない**——**落ちるのは
    // 「消した後の `ls` に名前が無い」判定だけである。**
    #[cfg(feature = "unlink-ignore-request-test")]
    return 0;

    #[cfg(not(feature = "unlink-ignore-request-test"))]
    {
        let removed = crate::vfs::with_root_image_mut(|image| {
            common::ext2::unlink_file(image, &layout, dir.number, name)
        });
        match removed {
            Some(Ok(())) => 0,
            Some(Err(error)) => (-errno_for_alloc(error)) as u64,
            // 複製前は書けない（埋め込みを可変にしない）。
            None => (-EROFS) as u64,
        }
    }
}

/// [`sys_directory`] がどちらを行うか（DIR-1c）。
enum DirectoryOp {
    /// `mkdir`。
    Create,
    /// `rmdir`。
    Remove,
}

/// `mkdir(path)` と `rmdir(path)` の本体（DIR-1c）。
///
/// **利用者は `/bin/mkdir` と `/bin/rmdir` である。**
///
/// # 1 つにまとめてある
///
/// **違うのは `common::ext2` のどちらを呼ぶかだけである。**
/// **パスのコピー・親と名前への割り・親がディレクトリであることの確認は同じ**
/// ——**分けると、同じ手順を 2 つ持つことになる。**
///
/// # `mkdir -p` は無い
///
/// **親が無ければ `-ENOENT` である。** **途中を作る形は、
/// 「どこまで作ったか」を戻す判断が要る**（途中で失敗したとき）。
/// **要る者が来てから作る。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_directory(
    path: u64,
    op: DirectoryOp,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let mut buf = [0u8; PATH_MAX];
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let len = match unsafe { copy_user_path(&mut buf, path, page_table_root, direct_map) } {
        Ok(len) => len,
        Err(errno) => return (-errno) as u64,
    };

    let (parent, name) = match split_parent_and_name(&buf[..len]) {
        Ok(split) => split,
        Err(errno) => return (-errno) as u64,
    };

    let layout = match crate::vfs::root_filesystem() {
        Ok(fs) => fs.layout(),
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };
    let dir = match crate::vfs::root_filesystem().and_then(|fs| fs.lookup(parent)) {
        Ok(dir) => dir,
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };
    if !dir.is_directory() {
        return (-ENOTDIR) as u64;
    }

    let done = crate::vfs::with_root_image_mut(|image| match op {
        DirectoryOp::Create => {
            common::ext2::create_directory(image, &layout, dir.number, name).map(|_| ())
        }
        DirectoryOp::Remove => common::ext2::remove_directory(image, &layout, dir.number, name),
    });
    match done {
        Some(Ok(())) => 0,
        Some(Err(error)) => (-errno_for_alloc(error)) as u64,
        // 複製前は書けない（埋め込みを可変にしない）。
        None => (-EROFS) as u64,
    }
}

/// `open(path, flags, mode)` の本体（S10-b）。
///
/// # `openat`（257）はまだ無い
///
/// **ZeikOS には作業ディレクトリが無かった**ので（2026-11-02 まで）、`dirfd` に渡すものが無い。
/// **`AT_FDCWD` を受けるだけの引数を置いても、区別できる振る舞いが書けない**
/// （`exit_group` を置いていなかった理由（[`dispatch`] の doc）と同じ形である）。
/// そう考えて、作業ディレクトリを持つ段階で足すことにしていた。
///
/// **この前提は 2026-10-04 に変わった**（`ADR-0074`）。Linux 向けの libc には、ファイルを開くときに `open` ではなく
/// `openat` を呼ぶものがある（glibc。実測）。Linux のプログラムを動かす段で足す。**2026-11-02 から作業ディレクトリはいつも
/// `/` である**（`ADR-0043` の Addendum。相対パスは `/` から引く）ので、`AT_FDCWD` は `/` を指す形になる見込みである。
///
/// # 順序に意味がある
///
/// **フラグを先に見る。** 書き込みで開かれたなら、**パスを読む前に `-EROFS` である**
/// ——読み取り専用のファイルシステムに対して、そのパスが在るかどうかは答えるべき
/// ことではない。
///
/// # パスはユーザー空間から来る
///
/// **`UserSlice` とウィンドウがそのまま効く**（S9-b-3-2b で 1 つに畳んだウィンドウ）。
/// NUL 終端なので長さが先に分からないが、**ページ単位で検証しながら進む**ので、
/// **踏み込む前に検証するという契約は崩れない。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_open(path: u64, flags: u64, page_table_root: PhysAddr, direct_map: DirectMap) -> u64 {
    // **受理は 2 つの形だけである（zi-c。ADR-0037）**——O_RDONLY と
    // O_WRONLY|O_TRUNC。**それ以外は従来どおり -EROFS**（bare O_WRONLY も
    // 拒む——位置書きの部品が無く、:w の全置換には O_TRUNC の形が対応する。
    // O_CREAT / O_APPEND は「決めないこと」である）。
    // **e-5 で `O_CREAT` が加わった**（ADR-0037 の Addendum）。**受理するのは
    // `O_WRONLY|O_TRUNC` と `O_WRONLY|O_CREAT|O_TRUNC` の 2 つの形である。**
    // **`O_CREAT` 単独は受けない**——**位置書きの部品が無いので、
    // 作った後にできるのは全置換だけである**（`O_TRUNC` と同じ形になる）。
    // **`O_RDWR` も、`O_TRUNC` を伴う形だけ受ける**（`ADR-0087` の決定 5。2026-10-16。Seinas のロックファイルは
    // `O_RDWR|O_CREAT|O_TRUNC|O_CLOEXEC` で開く）。書きの部品は追記のままなので、`O_TRUNC` の無い `O_RDWR` は
    // `-EROFS` のまま（位置書きになってしまう形は受けない。ADR の決定 5 を、この 1 点で狭めた）。
    // **`O_CLOEXEC` は fd の `FD_CLOEXEC` の印に持つだけである**（2026-10-20。`exec` が無いので効き目は無い）——`O_WRITE_INTENT` にも `O_ACCMODE` にも入らない。
    let mut buf = [0u8; PATH_MAX];
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let len = match unsafe { copy_user_path(&mut buf, path, page_table_root, direct_map) } {
        Ok(len) => len,
        Err(errno) => return (-errno) as u64,
    };

    // **fd の表の空きは、パスをコピーした直後に見る**（2026-11-30。`ADR-0091` の Addendum）。空きが無ければ `-EMFILE` を返し、
    // ファイルを作ることも、長さ 0 へ切ることもしない。Linux の `do_sys_openat2` も、パスをコピーした後、引く前に番号を取る。
    // 以前は作って切った後に表へ置こうとして断っていたので、`-EMFILE` を返したのに中身が消え、無かったファイルが残った。
    if !open_has_free_slot() {
        return (-EMFILE) as u64;
    }

    // **`/dev/fb0` は名前で分ける**（2026-10-07。`ADR-0083`。Linux の fbdev の道。ext2 に `/dev` は無い——`readlink` の
    // `/proc/self/exe` と同じ形）。開き方（`O_RDWR` でも `O_RDONLY` でも）は見ない。中身は `SYS_OPEN_SCREEN` と同じ画面の fd
    // だが、**書けば映る形**で、利用者は `FBIOZPRESENT` を打たない。ほかの `/dev/…` は、今までどおり ext2 に無いので `-ENOENT`。
    if &buf[..len] == DEV_FB0 {
        return open_screen_from_ring3(ScreenOpenedBy::DevFb0 {
            cloexec: flags & O_CLOEXEC != 0,
        });
    }

    let create = flags & O_CREAT != 0;
    let write_intent = flags & O_WRITE_INTENT & !O_CREAT;
    let access = flags & O_ACCMODE;
    let write_form = (access == O_WRONLY || access == O_RDWR) && write_intent == O_TRUNC;
    if !write_form && (access != O_RDONLY || flags & O_WRITE_INTENT != 0) {
        return (-EROFS) as u64;
    }

    let fs = match crate::vfs::root_filesystem() {
        Ok(fs) => fs,
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };
    let inode = match fs.lookup(&buf[..len]) {
        Ok(inode) => inode,
        // **無ければ作る（e-5。`O_CREAT`）。** **作るのは書きの形のときだけである。**
        Err(common::ext2::Ext2Error::NotFound) if write_form && create => {
            // SAFETY: この関数は Ring 3 からの入口で、イメージは BKL の内側にある。
            match create_and_lookup(&buf[..len]) {
                Ok(inode) => inode,
                Err(errno) => return (-errno) as u64,
            }
        }
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };

    let file = if write_form {
        // **既存の通常ファイルだけを書きで開ける。** ディレクトリ等は拒む
        // （Linux の EISDIR に相当する形は要る者が出たら分ける。いまは
        // 「書けない」で足りるので -EROFS に寄せる）。
        if !inode.is_regular_file() {
            return (-EROFS) as u64;
        }
        // **open の時点で長さ 0 へ切る（O_TRUNC の意味）。**
        //
        // 破壊テスト (zi-c, open-skip-truncate-test): 切らない。**古い中身の後ろへ
        // 追記され、読み戻しが「古い+新しい」の連結になる**——syscall-test の
        // 読み戻しの検算（58 番）が検出する。
        #[cfg(not(feature = "open-skip-truncate-test"))]
        {
            let layout = match crate::vfs::root_filesystem() {
                Ok(fs) => fs.layout(),
                Err(e) => return (-errno_for_ext2(e)) as u64,
            };
            // **共有借用はもう生きていない。** `layout` は `Copy` のコピーで、
            // `fs` は上の束で落ちている（`common::ext2::Layout` の doc の形）。
            let truncated = crate::vfs::with_root_image_mut(|image| {
                common::ext2::truncate_to(image, &layout, inode.number, 0)
            });
            match truncated {
                Some(Ok(())) => {}
                Some(Err(_)) => return (-EIO) as u64,
                // 複製前は書けない（埋め込みを可変にしない）。
                None => return (-EROFS) as u64,
            }
        }
        crate::vfs::File::writable(crate::vfs::Inode::from_ext2(inode))
    } else {
        crate::vfs::File::new(crate::vfs::Inode::from_ext2(inode))
    };
    crate::vfs::with_current_files(|files| {
        match files.insert_with_cloexec(file, flags & O_CLOEXEC != 0) {
            Ok(fd) => fd as u64,
            Err(e) => (-errno_for_file_table(e)) as u64,
        }
    })
}

/// ext2 の `file_type` を `getdents64` の `d_type` へコピーする（S10-b）。
///
/// # 値が違う
///
/// **ext2 は 1=REG・2=DIR、`d_type` は 8=REG・4=DIR である。**
/// **番号が別の体系なので、コピーするのではなく引き当てる。** Linux も同じことを
/// している（`fs_ftype_to_dtype`）。
///
/// # 表に無い値は [`DT_UNKNOWN`] である
///
/// **`d_type` は「分からない」を表せる**ので、知らない種別は 0 で返す。
/// **symlink（ext2 の 7）は載せていない**——**この値を実測で確かめていない**
/// （イメージに symlink が無く、`ext2fs` のヘッダもこの環境に無い）。
/// **確かめていないものを表に書かない。** symlink は実装しないと宣言してある
/// （`docs/roadmap.md` の S10）ので、載せなくても `DT_UNKNOWN` で正しく答える。
fn dirent_type_for(file_type: u8) -> u8 {
    match file_type {
        common::ext2::DIRENT_TYPE_REGULAR => DT_REG,
        common::ext2::DIRENT_TYPE_DIRECTORY => DT_DIR,
        _ => DT_UNKNOWN,
    }
}

/// `getdents64(fd, dirp, count)` の本体（S10-b）。
///
/// # 収まらないレコードは書かない
///
/// **Linux の振る舞いを実測で確かめた。**
///
/// - **最初の 1 つも収まらない**なら `-EINVAL`（バッファが 0・8・16 バイトのとき）
/// - **収まるぶんだけ書く**（32 バイト渡しても、24 バイトのレコード 1 つで返る）
/// - **終端では 0 を返す**
///
/// **途中で切ったレコードは書かない。** 呼び出し側は `d_reclen` を頼りに歩くので、
/// 半端なレコードがあると歩けなくなる。
///
/// # 線4 がここで再来する
///
/// **`d_reclen` を積み上げる側にも上限が要る。** 上限は
/// **ユーザーバッファの残り**で、**1 レコードは必ず [`DIRENT64_HEADER_LEN`] より
/// 大きい**ので、書くたびに残りは必ず減る。**走査そのものの停止性は
/// `common::ext2` の側が持っている**（`rec_len` の 3 条件）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_getdents64(
    fd: u64,
    dirp: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let opened = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .map(|file| file.inode().map(|inode| (*inode, file.offset())))
    });
    let (inode, from) = match opened {
        Ok(Some(pair)) => pair,
        // **端末はディレクトリではない（S11-10）。** `getdents64` は拒む。
        Ok(None) => return (-ENOTDIR) as u64,
        Err(e) => return (-errno_for_file_table(e)) as u64,
    };
    if !inode.is_directory() {
        return (-ENOTDIR) as u64;
    }

    // **踏み込む前に検証する。** 書く量は `count` を越えない。
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) =
        (unsafe { validate_user_range_for_write(page_table_root, direct_map, dirp, count) })
    else {
        return (-EFAULT) as u64;
    };

    let fs = match crate::vfs::root_filesystem() {
        Ok(fs) => fs,
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };
    let entries = match fs.directory_entries_from(inode.ext2(), from) {
        Ok(entries) => entries,
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };

    let mut written = 0u64;
    let mut next_from = from;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => return (-errno_for_ext2(e)) as u64,
        };

        // **長さの規則（NUL を数えて 8 バイト境界へ切り上げる）と欄の位置は abi の `dirent64_record_len` と
        // `dirent64_record` で、値と、収まるかどうかの判断はここである**（`ADR-0071` の決定 1 の 2 で分けた。2026-09-30）。
        let reclen = dirent64_record_len(entry.name.len());

        if written + reclen as u64 > count {
            // 収まらない。**書けたぶんで止める**（Linux と同じ）。
            break;
        }

        let mut record = [0u8; DIRENT64_MAX_RECORD];
        let put_in_record = dirent64_record(
            &Dirent64 {
                ino: u64::from(entry.inode),
                off: entry.next_offset,
                kind: dirent_type_for(entry.file_type),
                name: entry.name,
            },
            &mut record,
        );
        let Some(reclen) = put_in_record else {
            // 名前が長すぎてレコードに収まらない。**イメージが壊れている。**
            return (-EIO) as u64;
        };

        // SAFETY: slice は検証済み。`written + reclen` は `count` を越えない。
        let put = unsafe { copy_to_user(&slice, written, &record[..reclen]) };
        if put != reclen {
            return (-EFAULT) as u64;
        }
        written += reclen as u64;
        next_from = entry.next_offset;
    }

    if written == 0 && next_from == from {
        // 1 つも書いていない。**終端なのか、バッファが狭すぎたのかを分ける。**
        // **狭すぎた側は `-EINVAL` である**（Linux の実測）。
        if fs
            .directory_entries_from(inode.ext2(), from)
            .map(|mut walk| walk.next().is_some())
            .unwrap_or(false)
        {
            return (-EINVAL) as u64;
        }
        return 0;
    }

    // 次の呼び出しが続きから読めるように、位置を進める。
    crate::vfs::with_current_files(|files| {
        if let Ok(file) = files.get_mut(fd as usize) {
            file.seek_to(next_from);
        }
    });
    written
}

/// 1 レコードの作業領域。**名前は ext2 の上限（255）まで。**
const DIRENT64_MAX_RECORD: usize = (DIRENT64_HEADER_LEN + 255 + 1).next_multiple_of(DIRENT64_ALIGN);

/// `CLOCK_REALTIME` の絶対の締切を断ったことを、名前のある行で残す（2026-10-20。`ADR-0090`）。**黙って `-EINVAL` に
/// しない**——壁の時計を持った後なので、受けると思って打つプログラムが出たときに、どこで断られたかを読めるようにする。
#[inline(never)]
#[cold]
fn refuse_realtime_deadline(what: &str) {
    serial_line(format_args!(
        "clock: {what} on CLOCK_REALTIME was refused with -EINVAL (absolute deadlines are taken on CLOCK_MONOTONIC \
         only; ADR-0090)"
    ));
}

/// `clock_settime(clockid, timespec)`（2026-10-20）。**時計は合わせない。** `CLOCK_REALTIME` は `-EPERM`（Linux の
/// 特権の無いプロセスと同じ答え）、ほかの時計は `-EINVAL`（Linux も単調な時計は合わせられない）。
///
/// **`timespec` は読まない**——Linux は `CLOCK_REALTIME` で先に `timespec` を読み、読めなければ `-EFAULT`、範囲の外なら
/// `-EINVAL` を返してから権限を見る。**ZeikOS は権限の答えだけを返す**（読むと新しい `unsafe` が要り、合わせない時計の
/// ために足すほどの理由が無い）。
fn sys_clock_settime(clockid: u64) -> u64 {
    if clockid == CLOCK_REALTIME {
        (-EPERM) as u64
    } else {
        (-EINVAL) as u64
    }
}

/// `clock_gettime`（W2-d+）。**`CLOCK_MONOTONIC` と `CLOCK_REALTIME` を答える。**
///
/// # `CLOCK_REALTIME` は、起動時に RTC が読めたときだけ答える（2026-10-20）
///
/// **壁の時計は、起動時に RTC から読んだ秒に、単調なティックの経過を足したものである**
/// （`crate::machine::pc::boot_wall_clock`、`common::time::wall_clock_from`）。**読めなかったら `-EINVAL` を返す**
/// ——**0 を返して黙って答えると嘘の時刻が広がる**（以前からの決まり。RTC が無かった間は、いつも `-EINVAL` だった）。
/// ほかの時計（`_COARSE`・`BOOTTIME` など）は打つものが無いので受けない（`-EINVAL`）。
///
/// # 秒とナノ秒は 1 本のティックから導く
///
/// **1 ティックは 10ms である**（実測で 100.000 Hz）。**周波数はカーネルの値を読む**
/// ——**定数をコピーすると、周波数を変えた日に片方だけが古くなる。**
///
/// **粒度は 10ms のままである。** **Wayland のミリ秒の分解能は形式として満たすが、
/// 入力の時刻印を付ける段階で足りるかを判断すること**（`ADR-0062`）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_clock_gettime(
    clockid: u64,
    out: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let ticks = crate::arch::x86_64::monotonic_ticks();
    let hz = u64::from(crate::machine::pc::timer_frequency_hz());
    // **換算はホストで固定してある**（`common::time`）。
    let (secs, nsecs) = match clockid {
        CLOCK_MONOTONIC => {
            // 破壊テスト (W2-d+, clock-goes-backwards): 呼ぶたびに減る値を返す。**単調さが壊れる。**
            // **値はもっともらしいまま進むので、2 回読んで比べる検算でしか検出されない。**
            #[cfg(feature = "clock-goes-backwards")]
            let ticks = u64::MAX - ticks;
            common::time::timespec_from_ticks(ticks, hz)
        }
        CLOCK_REALTIME => {
            let Some((seconds_at_read, ticks_at_read)) = crate::machine::pc::boot_wall_clock()
            else {
                return (-EINVAL) as u64;
            };
            // 破壊テスト (2026-10-20, realtime-without-elapsed): 経過を足さず、起動時の秒だけを返す。
            // 破壊テスト (2026-10-20, realtime-drifts-from-monotonic): 経過を 2 倍にして進める。
            let ticks = if cfg!(feature = "realtime-without-elapsed") {
                ticks_at_read
            } else if cfg!(feature = "realtime-drifts-from-monotonic") {
                ticks.saturating_add(ticks.saturating_sub(ticks_at_read))
            } else {
                ticks
            };
            common::time::wall_clock_from(seconds_at_read, ticks_at_read, ticks, hz)
        }
        _ => return (-EINVAL) as u64,
    };

    // **値はここで決め、`struct timespec` の欄へ書くのは abi の `timespec_bytes` に任せる**（`ADR-0071` の決定 1 の 2 で
    // 分けた。2026-09-30）。**符号つきへ移しても値は変わらない**——秒の数はティックの数を周波数で割った値で、
    // `i64` の上限に届かない。
    let buf = timespec_bytes(&Timespec {
        sec: secs as i64,
        nsec: nsecs as i64,
    });

    // **踏み込む前に検証する。**
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) = (unsafe {
        validate_user_range_for_write(page_table_root, direct_map, out, TIMESPEC_LEN as u64)
    }) else {
        return (-EFAULT) as u64;
    };
    // SAFETY: slice は検証済みで、長さは TIMESPEC_LEN ちょうどである。
    unsafe { copy_to_user(&slice, 0, &buf) };
    0
}

/// `arch_prctl(code, address)` の本体（2026-10-05）。**FS と GS の基底を、入れる・訊く。**
///
/// Linux 向けの libc は、起動の途中で `ARCH_SET_FS` を呼び、スレッドローカルの領域（TLS）のアドレスを FS の基底に
/// 入れる。**基底は「ユーザーの実行の文脈が持つレジスタ」で、切り替えと、子の起動の前後で保存・復元される**
/// （`arch` の `user_registers`）。
///
/// - `ARCH_SET_FS`・`ARCH_SET_GS`: `address` を基底にする。**ユーザーの範囲の正準なアドレスでなければ `-EPERM`**
///   （Linux と同じ値。カーネルのアドレスと、正準でないアドレスを断る）。
/// - `ARCH_GET_FS`・`ARCH_GET_GS`: 今の基底を、`address` の指す 8 バイトへ書く。**書けないアドレスなら `-EFAULT`。**
/// - それ以外の `code`: `-EINVAL`（Linux には、影のスタックなどの `code` も在る。受けていない）。
///
/// **GS も、ユーザーに使わせる。** カーネルは GS を使わず、`swapgs` も無いので、ユーザーの GS の基底はカーネルの
/// 動きに関わらない。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること（遠征の中で呼ぶ）。
unsafe fn sys_arch_prctl(
    code: u64,
    address: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    sys_arch_prctl_body(code, address, page_table_root, direct_map)
}

/// ユーザーのアドレスから、決まった長さの値を読む（2026-10-06。小物の呼び出しの共通の形）。**範囲を検証してからコピーする。**
/// 読めなければ `None`（呼ぶ側が `-EFAULT` にする）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。
unsafe fn read_user_fixed<const N: usize>(
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    address: u64,
) -> Option<[u8; N]> {
    // SAFETY: 呼び出し元契約による。
    let slice = unsafe { validate_user_range(page_table_root, direct_map, address, N as u64) }?;
    let mut bytes = [0u8; N];
    // SAFETY: slice は検証済みで、長さは N ちょうどである。
    (unsafe { copy_from_user(&mut bytes, &slice) } == N).then_some(bytes)
}

/// ユーザーのアドレスへ、決まった長さの値を書く（2026-10-06）。**範囲を検証してからコピーする。** 書けなければ `false`。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。
unsafe fn write_user_fixed(
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    address: u64,
    bytes: &[u8],
) -> bool {
    // SAFETY: 呼び出し元契約による。
    let Some(slice) = (unsafe {
        validate_user_range_for_write(page_table_root, direct_map, address, bytes.len() as u64)
    }) else {
        return false;
    };
    // SAFETY: slice は検証済みで、長さは bytes.len() ちょうどである。
    unsafe { copy_to_user(&slice, 0, bytes) == bytes.len() }
}

/// [`crate::process_state::StateError`] を errno へコピーする。
fn errno_for_state(error: crate::process_state::StateError) -> u64 {
    use crate::process_state::StateError;
    match error {
        StateError::Invalid => (-EINVAL) as u64,
        StateError::TooSmall => (-ENOMEM) as u64,
    }
}

/// `rt_sigaction(sig, act, oldact, sigsetsize)`（2026-10-06。`ADR-0081`）。**登録して、前の登録を返す。配送はしない。**
///
/// `sigsetsize` は 8 だけ（Linux と同じ）。`act` が 0 なら問い合わせ、`oldact` が 0 なら返さない。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること（遠征の中で呼ぶ）。
#[inline(never)]
unsafe fn sys_rt_sigaction(
    signal: u64,
    act: u64,
    oldact: u64,
    sigsetsize: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    use crate::process_state::SigAction;

    if sigsetsize != 8 {
        return (-EINVAL) as u64;
    }
    let new = if act == 0 {
        None
    } else {
        // SAFETY: 呼び出し元契約をそのまま渡す。
        match unsafe { read_user_fixed::<32>(page_table_root, direct_map, act) } {
            Some(bytes) => Some(SigAction::from_bytes(&bytes)),
            None => return (-EFAULT) as u64,
        }
    };
    let old = match crate::process_state::with_current(|state| state.set_action(signal, new)) {
        Ok(old) => old,
        Err(error) => return errno_for_state(error),
    };
    if oldact != 0 {
        // SAFETY: 呼び出し元契約をそのまま渡す。
        let written =
            unsafe { write_user_fixed(page_table_root, direct_map, oldact, &old.to_bytes()) };
        if !written {
            return (-EFAULT) as u64;
        }
    }
    0
}

/// `rt_sigprocmask(how, set, oldset, sigsetsize)`（2026-10-06）。**マスクを控えて、前のマスクを返す。** 配送が無いので
/// 値は振る舞いに効かない——控えるのは、問い合わせに同じ値を返すためである。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。
#[inline(never)]
unsafe fn sys_rt_sigprocmask(
    how: u64,
    set: u64,
    oldset: u64,
    sigsetsize: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    if sigsetsize != 8 {
        return (-EINVAL) as u64;
    }
    let new = if set == 0 {
        None
    } else {
        // SAFETY: 呼び出し元契約をそのまま渡す。
        match unsafe { read_user_fixed::<8>(page_table_root, direct_map, set) } {
            Some(bytes) => Some(u64::from_le_bytes(bytes)),
            None => return (-EFAULT) as u64,
        }
    };
    let old = match crate::process_state::with_current(|state| state.change_mask(how, new)) {
        Ok(old) => old,
        Err(error) => return errno_for_state(error),
    };
    if oldset != 0 {
        // SAFETY: 呼び出し元契約をそのまま渡す。
        let written =
            unsafe { write_user_fixed(page_table_root, direct_map, oldset, &old.to_le_bytes()) };
        if !written {
            return (-EFAULT) as u64;
        }
    }
    0
}

/// `sigaltstack(ss, old_ss)`（2026-10-06）。**控えて、前の値を返す。** 代替スタックの上で何かを走らせることは、
/// 配送が無いので、まだ無い。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。
#[inline(never)]
unsafe fn sys_sigaltstack(
    ss: u64,
    old_ss: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    use crate::process_state::AltStack;

    let new = if ss == 0 {
        None
    } else {
        // SAFETY: 呼び出し元契約をそのまま渡す。
        match unsafe { read_user_fixed::<24>(page_table_root, direct_map, ss) } {
            Some(bytes) => Some(AltStack::from_bytes(&bytes)),
            None => return (-EFAULT) as u64,
        }
    };
    let old = match crate::process_state::with_current(|state| state.set_alt_stack(new)) {
        Ok(old) => old,
        Err(error) => return errno_for_state(error),
    };
    if old_ss != 0 {
        // SAFETY: 呼び出し元契約をそのまま渡す。
        let written =
            unsafe { write_user_fixed(page_table_root, direct_map, old_ss, &old.to_bytes()) };
        if !written {
            return (-EFAULT) as u64;
        }
    }
    0
}

/// このカーネルが返すプロセスの番号（`getpid`。2026-10-06）。**どのプロセスでも 1 である**（既存の制限。`ADR-0085` の
/// 決定 8。プロセスの番号を分けるのは `fork` の段）。**主スレッドの tid も同じ 1 で**（`crate::task::MAIN_THREAD_TID`）、
/// 池のスレッドのタスクの tid は 2 からである（M3a。2026-10-14 まで、スレッドが無かったので `gettid` と
/// `set_tid_address` もこの値を返していた）。
const THE_ONLY_TID: u64 = 1;

/// 既定の振る舞いが「無視」のシグナル（`SIGCHLD`・`SIGURG`・`SIGWINCH`）と、止まっているプロセスを続ける `SIGCONT`。
/// `tkill` で自分へ送っても、何も起きずに 0 が返る（Linux と同じ）。
const SIGNALS_IGNORED_BY_DEFAULT: [u64; 4] = [17, 18, 23, 28];

/// `tkill(tid, sig)` の本体（2026-10-06。`ADR-0081` の続き）。**自分のプロセスの tid（主スレッドの 1 と、生きている
/// スレッドのもの）以外は `-ESRCH`。**
///
/// **配送は無い。** 登録が `SIG_IGN` のシグナルと、既定が「無視」のシグナルは、何も起きずに 0。**それ以外（既定が
/// 終了・コアダンプ・停止のものと、ハンドラを登録したもの）は、名指しの行を出してプロセスを終わらせる**——
/// 終了状態は `128 + sig`（シェルが「シグナルで終わった」と見せる値）。musl の `abort` は `tkill(gettid(), SIGABRT)` を
/// 打つので、落ちたプログラムは 134 で終わる。ハンドラを登録したシグナルを呼べない差は、`docs/deferred-decisions.md`
/// の「シグナルの配送」の行。`sig` が 0 なら、居るかどうかの問い合わせで、0 を返す。
fn sys_tkill(tid: u64, sig: u64) -> u64 {
    // **受けるのは自分のプロセスの tid だけである**（M3a。2026-10-14。`ADR-0085` の決定 8）——主スレッドの 1 と、同じ
    // スロットの生きているスレッドの tid。どれに送っても、配送が無いので、プロセスを終わらせる形は同じである。
    if tid != THE_ONLY_TID
        && !crate::task::slot_has_live_thread_with_tid(
            crate::arch::x86_64::current_excursion_slot(),
            tid,
        )
    {
        return (-ESRCH) as u64;
    }
    if sig == 0 {
        return 0;
    }
    if sig > crate::process_state::SIGNAL_COUNT as u64 {
        return (-EINVAL) as u64;
    }
    let ignored = crate::process_state::with_current(|state| {
        state.action(sig).handler == crate::process_state::SIG_IGN
    });
    if ignored || SIGNALS_IGNORED_BY_DEFAULT.contains(&sig) {
        return 0;
    }
    state()
        .signal_that_ended_the_process
        .store(sig, Ordering::SeqCst);
    state()
        .process_exit_status
        .store(128 + sig, Ordering::SeqCst);
    mark_process_exited();
    0
}

/// `mprotect` の `prot` の、下へ伸びる印（Linux の `PROT_GROWSDOWN`。2026-10-09）。`PROT_GROWSUP` と両立しない。
const PROT_GROWSDOWN: u64 = 0x0100_0000;
/// `mprotect` の `prot` の、上へ伸びる印（Linux の `PROT_GROWSUP`。2026-10-09）。
const PROT_GROWSUP: u64 = 0x0200_0000;
/// `prot` の `PROT_SEM`（Linux の値 0x8。2026-10-09）。x86 の `mprotect` は受けて、何もしない。
const PROT_SEM: u64 = 0x8;

/// `readv`・`writev` の `iovcnt` の上限（Linux の `UIO_MAXIOV`）。越えれば `-EINVAL`。
const UIO_MAXIOV: u64 = 1024;

/// 1 回の `readv`・`writev` で動かすバイトの上限（Linux の `MAX_RW_COUNT` = `INT_MAX & PAGE_MASK`）。合計がこれを越える
/// 分は、Linux と同じに切り詰める（`-EINVAL` にはしない）。
const MAX_RW_COUNT: u64 = 0x7fff_f000;

/// [`IOV_COPIES`] の置き場の数。スロットごとの主スレッドと、スレッドの池のタスク（どのスロットのスレッドにもなる）の数を
/// 足したもの。
const IOV_COPY_OWNERS: usize = crate::arch::x86_64::USER_TASK_SLOTS + crate::task::THREAD_TASKS;

/// `readv`・`writev` が、I/O の前に取り込んだ `struct iovec` のコピー（`iov_base`・`iov_len`。2026-10-09）。**走っている流れ
/// （スロットの主スレッドか、池のタスク）ごとに 1 つ**（2026-10-23。[`iov_copy_owner`]）——1 本の `read`・`write` はパイプや
/// ソケットで眠るので、その間に同じプロセスの別のスレッドが `readv`・`writev` を呼べる。以前はスロットごとに 1 つで、
/// 起きた側が次の本を、別のスレッドが上書きした `(base, len)` で動かしていた。1 つの流れの中で同時に走るのは 1 本だけである
/// （入れ子の `spawn` の親は `spawn` の中で待つ）。
///
/// 1 つが 1,024 本で 16 KiB なので、全体は 16 KiB × [`IOV_COPY_OWNERS`]（今は 6 つで 96 KiB）の `.bss` になる。遠征スタックに
/// 置かないのは、ガードページ 1 枚の前提（スタック上の 1 つの物は 4,096 バイト以下）を越えるためである。
/// `Locked` は割り込みを禁止するので、ユーザーのアドレスを読む間は持たない（1 本ずつ取って置く）。
static IOV_COPIES: [common::critical::Locked<[(u64, u64); UIO_MAXIOV as usize]>; IOV_COPY_OWNERS] =
    [const { common::critical::Locked::new([(0, 0); UIO_MAXIOV as usize]) }; IOV_COPY_OWNERS];

/// 今走っている流れの [`IOV_COPIES`] の番号。池のタスクなら `USER_TASK_SLOTS` から先、主スレッドならスロットの番号。
fn iov_copy_owner() -> usize {
    match crate::task::current_thread_index() {
        Some(index) => crate::arch::x86_64::USER_TASK_SLOTS + index,
        None => crate::arch::x86_64::current_excursion_slot(),
    }
}

/// `readv(fd, iov, iovcnt)`・`writev(fd, iov, iovcnt)` の本体（2026-10-06。musl の stdio が打つ）。
///
/// **I/O の前に、`struct iovec`（`iov_base`・`iov_len`。16 バイト）の配列を全部カーネルへ取り込み、確かめを済ませる**
/// （2026-10-09。Linux の `import_iovec` と同じ順序）。
/// 1. 1 本ずつ読み（読めなければ `-EFAULT`）、`iov_len` を符号つきで見て負なら（`SSIZE_MAX` を越えるなら）`-EINVAL`。
///    Linux の `copy_iovec_from_user`。
/// 2. 1 本ずつ、範囲がユーザーのアドレスに収まるかを見て（`access_ok`）、収まらなければ `-EFAULT`。合計が [`MAX_RW_COUNT`] を
///    越える分は切り詰める（足し算はあふれない）。Linux の `__import_iovec`。
/// 3. 取り込んだコピーで、`read`・`write` を 1 本ずつ呼ぶ（`iov_len` が 0 の本は飛ばす——musl は `writev` の 2 本目に
///    `NULL`/0 を渡すことが在る）。
///
/// **1 と 2 で断るときは、何も動かしていない**——先頭が正しく 2 本目が不正な形でも、先頭を書かずに断る。**以前は 1 本ずつ
/// 読んでは動かしていて、`SSIZE_MAX` を越える `iov_len` も断らず、不正な本の前の本を書いてから止まっていた。**
/// 返すのは、動いたバイトの合計。**3 の途中の本で失敗したら（マップされていないページへの `-EFAULT` など）、それまでに動いた分が
/// 在ればその数を、無ければその失敗を返す**（Linux と同じ部分的な転送）。**`readv` は、1 本が短く終わったら（要らない分を
/// 待たないため）、または 0（終わり）なら、そこで止める。**
///
/// **`readv` は、何か読めた後の置き場では待たない**（2026-12-13。[`Waiting::Never`]）。Linux のパイプ・ソケット・端末は、
/// `iovec` の全部を 1 回の読みとして扱い、何か読めたら待たずに返す（`pipe_read`）。**以前は 1 本目を満たした後に 2 本目で
/// `read` を呼び、パイプが空なら次のデータか EOF まで眠っていた**——musl の stdio は `readv` で読むので、パイプを `fgets` で
/// 読むプログラムが止まりうる。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn vectored_from_ring3(
    write: bool,
    fd: u64,
    iov: u64,
    iovcnt: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if iovcnt > UIO_MAXIOV {
        return (-EINVAL) as u64;
    }
    let count = iovcnt as usize;
    let copies = &IOV_COPIES[iov_copy_owner()];
    // 1. 取り込む。読めなければ `-EFAULT`、負の長さは `-EINVAL`（前から順に、最初に当たったもの）。
    for index in 0..count {
        let Some(address) = iov.checked_add(index as u64 * 16) else {
            return (-EFAULT) as u64;
        };
        // SAFETY: 呼び出し元契約をそのまま渡す。
        let Some(bytes) = (unsafe { read_user_fixed::<16>(page_table_root, direct_map, address) })
        else {
            return (-EFAULT) as u64;
        };
        let base = u64::from_le_bytes(bytes[0..8].try_into().expect("8 bytes"));
        let len = u64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes"));
        if (len as i64) < 0 {
            return (-EINVAL) as u64;
        }
        copies.lock()[index] = (base, len);
    }
    // 2. 範囲を見て、合計を切り詰める（純粋な論理で、ユーザーのアドレスは読まない）。
    if let Err(errno) = check_iovecs(&mut copies.lock()[..count]) {
        return (-errno) as u64;
    }
    let mut total = 0u64;
    for index in 0..count {
        let (base, len) = copies.lock()[index];
        if len == 0 {
            continue;
        }
        // **何か読めた後は待たない**（[`Waiting::Never`]）。
        let waiting = if total > 0 {
            Waiting::Never
        } else {
            Waiting::Allowed
        };
        // SAFETY: 同上。
        let moved = unsafe {
            if write {
                sys_write(fd, base, len, page_table_root, direct_map, bkl)
            } else {
                sys_read(fd, base, len, waiting, page_table_root, direct_map, bkl)
            }
        };
        if (moved as i64) < 0 {
            return if total > 0 { total } else { moved };
        }
        total += moved;
        // **書きも、短く終わったらそこで止める**（2026-10-19。以前は読みだけだった）。ソケットとパイプの書きは、空きの分だけ
        // 入れて戻る（待たない印なら特に）ので、次の iovec へ進むと、書けなかった残りを飛ばして後ろを書き、相手が読む並びに
        // 穴が開く。
        if moved < len {
            break;
        }
    }
    total
}

/// 取り込んだ `iovec`（`(iov_base, iov_len)`。長さは負でないことを確かめ済み）の範囲を見て、合計を切り詰める（2026-10-09。
/// 純粋な論理。Linux の `__import_iovec` の 2 つ目の回）。**範囲がユーザーのアドレスに収まらない本が在れば `Err(EFAULT)`**
/// （長さ 0 でもアドレスは見る。Linux の `access_ok` と同じ）。合計が [`MAX_RW_COUNT`] を越える分は、その本の長さを縮め、
/// 後ろの本は 0 にする。足し算はあふれない（合計は上限を越えない）。
fn check_iovecs(iovecs: &mut [(u64, u64)]) -> Result<(), i64> {
    let mut total = 0u64;
    for (base, len) in iovecs.iter_mut() {
        if base
            .checked_add(*len)
            .is_none_or(|end| end > crate::arch::x86_64::USER_ADDRESS_LIMIT)
        {
            return Err(EFAULT);
        }
        let room = MAX_RW_COUNT - total;
        if *len > room {
            *len = room;
        }
        total += *len;
    }
    Ok(())
}

/// `set_tid_address(tidptr)`（2026-10-06）。**アドレスを控えて、スレッドの番号を返す。**
///
/// **池のスレッドのタスクから呼ばれたら、そのタスクの欄に控える**（M3a。2026-10-14。`clone` の `CLONE_CHILD_CLEARTID` と
/// 同じ欄。スレッドの `exit` がそこへ 0 を書く）。主スレッドのものはプロセスの表に控えるだけで、主スレッドの終わりに
/// 0 を書いて起こす形は、プロセスの終わり方の課題で決める（`ADR-0085` の後の課題の順の 3）。
fn sys_set_tid_address(address: u64) -> u64 {
    match crate::task::current_thread_index() {
        Some(index) => crate::task::set_thread_tid_address(index, address),
        None => crate::process_state::with_current(|state| state.set_tid_address(address)),
    }
    crate::task::current_tid()
}

/// `clone` のフラグ（`linux/sched.h`。M3a。2026-10-14）。
const CLONE_VM: u64 = 0x100;
const CLONE_FS: u64 = 0x200;
const CLONE_FILES: u64 = 0x400;
const CLONE_SIGHAND: u64 = 0x800;
const CLONE_PIDFD: u64 = 0x1000;
const CLONE_THREAD: u64 = 0x10000;
const CLONE_NEWNS: u64 = 0x20000;
const CLONE_SYSVSEM: u64 = 0x40000;
const CLONE_SETTLS: u64 = 0x80000;
const CLONE_PARENT_SETTID: u64 = 0x100000;
const CLONE_CHILD_CLEARTID: u64 = 0x200000;
const CLONE_DETACHED: u64 = 0x400000;
const CLONE_NEWIPC: u64 = 0x8000000;
const CLONE_NEWUSER: u64 = 0x10000000;
const CLONE_NEWPID: u64 = 0x20000000;
/// `clone` の下位 8 ビット（子が終わるときに親へ送るシグナル。`CSIGNAL`）。**`CLONE_THREAD` のときは Linux の legacy の
/// `clone` も見ない**（`kernel/fork.c` の `copy_process` は、スレッドなら `exit_signal` を -1 にする）ので、判定の前に外す。
const CSIGNAL: u64 = 0xff;
/// 受ける組（musl の `pthread_create`。glibc も同じ組に `CLONE_DETACHED` を付けない形で打つ。`ADR-0085` の決定 2）。
/// **`CLONE_DETACHED`（Linux が無視するフラグ）の有無は見ない。**
const THREAD_CLONE_FLAGS: u64 = CLONE_VM
    | CLONE_FS
    | CLONE_FILES
    | CLONE_SIGHAND
    | CLONE_THREAD
    | CLONE_SYSVSEM
    | CLONE_SETTLS
    | CLONE_PARENT_SETTID
    | CLONE_CHILD_CLEARTID;

/// `clone` のフラグの組をどう扱うか（M3a。2026-10-14）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloneRequest {
    /// musl の `pthread_create` の組。スレッドを 1 本起こす。
    Thread,
    /// Linux も `-EINVAL` で断る組（`kernel/fork.c` の `copy_process` の条件）。理由を添える。
    Invalid(&'static str),
    /// Linux では通るが、ここには無い組（`fork` の形など）。`-ENOSYS`（`ADR-0085` の決定 2）。
    Unsupported,
}

/// `clone` のフラグの組を分ける。**純粋な関数である**（ホストの単体試験が固定する）。
fn classify_clone_flags(flags: u64) -> CloneRequest {
    let flags = flags & !CSIGNAL;
    if flags & CLONE_THREAD != 0 && flags & CLONE_SIGHAND == 0 {
        return CloneRequest::Invalid("CLONE_THREAD without CLONE_SIGHAND");
    }
    if flags & CLONE_SIGHAND != 0 && flags & CLONE_VM == 0 {
        return CloneRequest::Invalid("CLONE_SIGHAND without CLONE_VM");
    }
    if flags & CLONE_THREAD != 0 && flags & (CLONE_NEWUSER | CLONE_NEWPID) != 0 {
        return CloneRequest::Invalid("CLONE_THREAD with CLONE_NEWUSER or CLONE_NEWPID");
    }
    if flags & CLONE_NEWNS != 0 && flags & CLONE_FS != 0 {
        return CloneRequest::Invalid("CLONE_NEWNS with CLONE_FS");
    }
    if flags & CLONE_NEWIPC != 0 && flags & CLONE_SYSVSEM != 0 {
        return CloneRequest::Invalid("CLONE_NEWIPC with CLONE_SYSVSEM");
    }
    if flags & CLONE_PIDFD != 0
        && flags & (CLONE_DETACHED | CLONE_THREAD | CLONE_PARENT_SETTID) != 0
    {
        return CloneRequest::Invalid(
            "CLONE_PIDFD with CLONE_DETACHED, CLONE_THREAD or CLONE_PARENT_SETTID",
        );
    }
    if flags & !CLONE_DETACHED == THREAD_CLONE_FLAGS {
        CloneRequest::Thread
    } else {
        CloneRequest::Unsupported
    }
}

/// `clone(flags, stack, parent_tid, child_tid, tls)` の本体（M3a。2026-10-14。`ADR-0085` の決定 2）。**スレッドを 1 本
/// 起こし、その tid を返す。**
///
/// **受けるのは musl の `pthread_create` の組だけである**（[`classify_clone_flags`]）。Linux が `-EINVAL` にする組はそのまま
/// `-EINVAL`、Linux では通るがここに無い組（`fork` の形）は `-ENOSYS`。**アドレスは、スタックがウィンドウの外なら `-EINVAL`、TLS が
/// ユーザーの範囲の正準なアドレスでなければ `-EPERM`（`arch_prctl` と同じ。Linux の `do_arch_prctl_64` も `-EPERM`）、
/// `parent_tid` と `child_tid` に書けなければ `-EFAULT`。** 池が尽きていれば `-EAGAIN`（Linux の `EAGAIN` は、スレッドの数の
/// 上限に当たったときの値である）。**断るのは全部、池を取る前である**（巻き戻すものは無い）。
///
/// **`CLONE_PARENT_SETTID` は、起こした直後にここで書く**（子はまだ走っていない。IF=0 のまま）。**`CLONE_CHILD_CLEARTID` の
/// アドレスは池のタスクの欄に控え、スレッドの `exit` が 0 を書く**（[`exit_thread_from_ring3`]）。`CLONE_CHILD_SETTID` は組に
/// 無い。
///
/// **[`syscall_entry`] が持つ**（[`SYS_SPAWN`] と同じ理由——親の文脈 `ctx` をコピーする。`dispatch` の引数では足りない）。
/// **`#[inline(never)]` は、文脈のコピーし（168 バイト）を `syscall_entry` の枠に載せないため。**
///
/// # Safety
///
/// `ctx` は Ring 3 からこのシステムコールで入った文脈であること。`page_table_root` / `direct_map` が稼働中のテーブルの
/// ものであること。BKL の内側（IF=0）で呼ぶこと。
#[inline(never)]
unsafe fn clone_from_ring3(
    ctx: &IrqContext,
    args: &[u64; 6],
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let (flags, stack, parent_tid, child_tid, tls) = (args[0], args[1], args[2], args[3], args[4]);
    match classify_clone_flags(flags) {
        CloneRequest::Thread => {}
        CloneRequest::Invalid(reason) => {
            serial_line(format_args!(
                "thread: clone refused: flags {flags:#x} are invalid on Linux too ({reason}); -EINVAL"
            ));
            return (-EINVAL) as u64;
        }
        CloneRequest::Unsupported => {
            serial_line(format_args!(
                "thread: clone refused: flags {flags:#x} are not the thread set {THREAD_CLONE_FLAGS:#x} (CLONE_DETACHED \
                 and the low 8 bits aside); a fork-like clone is not implemented; -ENOSYS"
            ));
            return (-ENOSYS) as u64;
        }
    }
    let (window_start, window_end) = user_window();
    if stack < window_start || stack >= window_end {
        serial_line(format_args!(
            "thread: clone refused: the stack {stack:#x} is outside the user window [{window_start:#x}, \
             {window_end:#x}); -EINVAL"
        ));
        return (-EINVAL) as u64;
    }
    if !crate::arch::x86_64::is_allowed_user_segment_base(tls) {
        serial_line(format_args!(
            "thread: clone refused: the tls {tls:#x} is not a canonical user address; -EPERM"
        ));
        return (-EPERM) as u64;
    }
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。書く前に、書けるアドレスかを見るだけである。
    let tid_slots_writable = unsafe {
        validate_user_range_for_write(page_table_root, direct_map, parent_tid, 4).is_some()
            && validate_user_range_for_write(page_table_root, direct_map, child_tid, 4).is_some()
    };
    if !tid_slots_writable {
        serial_line(format_args!(
            "thread: clone refused: parent_tid {parent_tid:#x} or child_tid {child_tid:#x} is not writable; -EFAULT"
        ));
        return (-EFAULT) as u64;
    }
    let image = ctx.thread_start_image(stack);
    let (_, tid) = match crate::task::start_thread_task(crate::task::ThreadStart {
        image: &image,
        user_stack: stack,
        tls,
        tid_address: child_tid,
    }) {
        Ok(started) => started,
        Err(crate::task::ThreadStartError::PoolExhausted) => {
            serial_line(format_args!(
                "thread: the pool of {} task(s) is exhausted ({} alive in this slot); clone returns -EAGAIN",
                crate::task::THREAD_TASKS,
                crate::task::live_threads_in_slot(crate::arch::x86_64::current_excursion_slot())
            ));
            return (-EAGAIN) as u64;
        }
    };
    // **`CLONE_PARENT_SETTID`。** 上で書けるアドレスだと見ている。子はまだ走っていない（IF=0 のまま。切り替えは入らない）。
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    if !unsafe {
        write_user_fixed(
            page_table_root,
            direct_map,
            parent_tid,
            &(tid as u32).to_le_bytes(),
        )
    } {
        serial_line(format_args!(
            "[ERROR] thread: parent_tid {parent_tid:#x} was writable a moment ago but the write of tid {tid} failed"
        ));
    }
    tid
}

/// 池のスレッドのタスクの `exit`（M3a。2026-10-14。`ADR-0085` の決定 3）。**戻らない。**
///
/// `CLONE_CHILD_CLEARTID` のアドレスが在れば 0 を書き（Linux と同じく、書けなくても止めない）、そのアドレスで待つ者を 1 本起こし
/// （`FUTEX_WAKE` と同じ。`ADR-0081` の Addendum）、`Finished` にして、BKL を解き、切り替えて二度と戻らない
/// （`crate::task::park_finished_thread_task`）。
///
/// # 捨てる枠に `Drop` の要るものを残さない
///
/// **ここと呼び手（[`syscall_entry`]）の枠は、切り替えた後は誰も戻らないので、`Drop` が走らない。** この関数の局所は
/// 整数だけで、BKL のガードは `bkl.take()` で解いてから切り替える。呼び手の枠に在るのは、文脈への参照・読み取った番号と
/// 引数（`Copy`）・スロットの状態への `'static` の参照だけである（`Box`・`Vec`・ロックのガードは無い）。
/// **`park_finished_thread_task` が、BKL と `InterruptGuard` を持っていないことを `debug_assert!` で確かめる。**
///
/// # Safety
///
/// Ring 3 からこのシステムコールで入った文脈で、今のタスクが池のタスク（`index`）であること。`page_table_root` /
/// `direct_map` が稼働中のテーブルのものであること。`bkl` は今持っているガードであること。
#[inline(never)]
unsafe fn exit_thread_from_ring3(
    index: usize,
    status: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> ! {
    let address = crate::task::thread_tid_address(index);
    let mut cleared = None;
    // 破壊テスト (M3a の 3-2, clone-no-clear-tid-test): `CLONE_CHILD_CLEARTID` のアドレスに 0 を書かず、起こしもしない。
    // 親の `join` はアドレスが 0 になるのを待ち続ける。
    if address != 0 && !cfg!(feature = "clone-no-clear-tid-test") {
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効（自分の空間のまま）。
        let written =
            unsafe { write_user_fixed(page_table_root, direct_map, address, &0u32.to_le_bytes()) };
        cleared = written.then_some(address);
        // **書いたアドレスで待つ者を 1 本起こす**（Linux の `CLONE_CHILD_CLEARTID` と同じ。musl の `pthread_join` は
        // `__thread_list_lock` のこのアドレスが 0 になるのを待つ）。
        if written {
            wake_futex_waiters(crate::arch::x86_64::current_excursion_slot(), address, 1);
        }
    }
    crate::task::mark_current_thread_finished(status, cleared);
    drop(bkl.take());
    crate::task::park_finished_thread_task()
}

/// 池のスレッドのタスクが、プロセスを終わらせる印の立った状態でシステムコールの入口に居る（`exit_group`・`tkill`・`futex` の
/// 行き詰まりを打った側か、別のスレッドが立てた印を入口か戻りで見た側。M3a の 3-1b。2026-10-14。`ADR-0085` の Addendum）。
/// **戻らない。**
///
/// 印（`process_exited` と終了ステータス）はスロットの表に在り、主スレッドが次のシステムコールの入口か戻りで見て出る
/// （[`syscall_entry`] の同じ分岐）。ここではそのスレッドを `Finished` にして、BKL を解き、切り替えて二度と戻らない。
/// **印を立てた側（`process_end_setter` が自分）は、同じスロットの待っているタスクを、理由を問わず全部起こす**
/// （`crate::task::wake_waiting_tasks_of_slot`。2026-10-20 に futex の待ちだけから広げた）——主スレッドが `join` の futex や
/// パイプ・epoll で眠っていても、起きて待ちの所（[`sleep_released`]）で印を見て `-EINTR` で戻り、システムコールの出口で出る。
///
/// # 捨てる枠に `Drop` の要るものを残さない
///
/// [`exit_thread_from_ring3`] と同じ——局所は整数だけで、BKL のガードは `bkl.take()` で解いてから切り替える。
#[inline(never)]
fn end_thread_after_process_exit(number: u64, bkl: &mut Option<crate::bkl::BklGuard>) -> ! {
    crate::task::mark_current_thread_finished_after_process_exit(
        number,
        state().process_exit_status.load(Ordering::SeqCst),
        process_end_set_by_current_thread(),
    );
    drop(bkl.take());
    crate::task::park_finished_thread_task()
}

/// 池のスレッドのタスクが Ring 3 で例外を起こしたので、プロセスを終わらせる印を立てる（M3a の 3-1b。2026-10-14）。
/// **終了ステータスは触らない**——終わり方は `Folded(ベクタ)` で、スロットの遠征の状態の記録から読む（主スレッドが同じ例外で
/// 終わるときと同じ符号）。呼ぶのは `crate::task::finish_thread_task_on_fault`。
pub fn mark_process_ended_by_thread_fault() {
    mark_process_exited();
}

/// `process_end_setter` の「主スレッド（池のタスクでない）」の値。
const NO_THREAD: usize = usize::MAX;

/// プロセスを終わらせる印を立て、立てた側（池の添字か主スレッド）を控える（M3a の 3-1b。2026-10-14）。**印を立てる所は
/// 全部ここを通る**（`exit`・`exit_group`・`tkill`・`futex` の行き詰まり・スレッドの例外）。
fn mark_process_exited() {
    let state = state();
    state.process_end_setter.store(
        crate::task::current_thread_index().unwrap_or(NO_THREAD),
        Ordering::SeqCst,
    );
    state.process_exited.store(true, Ordering::SeqCst);
}

/// Ctrl+C で終わった子の終了ステータス（2026-11-05。シェルの慣習の 128 + `SIGINT`）。
const INTERRUPTED_BY_CTRL_C_STATUS: u64 = 130;

/// 中断（Ctrl+C）の要求を、カーネルで待っている子へ届ける（2026-11-05。`ADR-0063` の Addendum）。**タイマの割り込みが、畳めなかった
/// ときに呼ぶ。BKL の内側である。**
///
/// それまでの Ctrl+C は、Ring 3 を走っている子を畳むだけで、カーネルで待っている子（`epoll_wait` で眠るコンポジタなど）には届かな
/// かった。届ける形は `exit_group` と同じで、そのスロットの終わりの印を立てて、待っているタスクを全部起こす。起きたタスクは待ちの
/// 所（`sleep_released`）で印を見て `-EINTR` で戻り、システムコールの出口で終わる。スレッドも同じ道で終わる。
///
/// 破壊テスト (2026-11-05, interrupt-ignores-waiters-test): 届けない（直す前の形）。**コンポジタが Ctrl+C で終わらず、
/// `--seinas-zeyes-test` の判定「the_compositor_ended_on_ctrl_c」が落ちる。**
pub fn deliver_interrupt_to_waiting_child() {
    if cfg!(feature = "interrupt-ignores-waiters-test") || !crate::input::interrupt_requested() {
        return;
    }
    let Some(slot) = crate::task::slot_of_waiting_child() else {
        return;
    };
    crate::input::take_interrupt_request();
    let state = &SYSCALL_STATE[slot];
    state
        .process_exit_status
        .store(INTERRUPTED_BY_CTRL_C_STATUS, Ordering::SeqCst);
    state.process_end_setter.store(NO_THREAD, Ordering::SeqCst);
    state.process_exited.store(true, Ordering::SeqCst);
    let woken = crate::task::wake_waiting_tasks_of_slot(slot);
    serial_line(format_args!(
        "interrupt: Ctrl+C reached the process waiting in the kernel on slot {slot}; {woken} task(s) woken, status {INTERRUPTED_BY_CTRL_C_STATUS}"
    ));
}

/// 今の池のスレッドのタスクが、プロセスを終わらせる印を立てた側か（[`end_thread_after_process_exit`] が、futex の待ちを
/// 起こすかを決める）。
fn process_end_set_by_current_thread() -> bool {
    match crate::task::current_thread_index() {
        Some(index) => state().process_end_setter.load(Ordering::SeqCst) == index,
        None => false,
    }
}

/// `spawn` をスレッドのために断った回数の累計（計測。2026-10-16）。**`join` の後の `spawn` が断られないことの確かめに
/// 使う**（`verify_linux_programs` が `m3a-spawn-from-thread-rust` の前後の差を見る）。
static SPAWN_REFUSED_FOR_THREADS: AtomicU64 = AtomicU64::new(0);

/// `SPAWN_REFUSED_FOR_THREADS` の値。
pub fn spawn_refusals_for_threads() -> u64 {
    SPAWN_REFUSED_FOR_THREADS.load(Ordering::Relaxed)
}

/// `spawn`（3 つの形のどれか）を、スレッドのために断るなら `-EAGAIN` を名指しの行と一緒に返す（M3a。`ADR-0085` の
/// 決定 3）。**3 つの入口（`spawn_from_ring3`・`spawn_detached_from_ring3`・`spawn_with_piped_stdin_from_ring3`）の先頭で
/// 呼ぶ**——`syscall_entry` に置くと、その枠（遠征スタックの高水位にそのまま乗る）が広がる。入れ子の子は同じスロットの
/// 欄を入れ替えて走るので、残ったスレッドが子の表を見てしまう。
#[inline(never)]
fn spawn_refused_for_threads(number: u64) -> Option<u64> {
    // 破壊テスト (M3a の 3-2, spawn-ignores-threads-test): 断らない。スレッドを持つプロセスとスレッドからの `spawn` が
    // そのまま進む。
    if cfg!(feature = "spawn-ignores-threads-test") {
        return None;
    }
    let refusal =
        crate::task::spawn_refusal_for_threads(crate::arch::x86_64::current_excursion_slot())?;
    Some(report_spawn_refused_for_threads(number, refusal))
}

/// `spawn` をスレッドのために断ったことを名指しして、`-EAGAIN` を返す（M3a）。
#[inline(never)]
#[cold]
fn report_spawn_refused_for_threads(number: u64, refusal: crate::task::SpawnRefusal) -> u64 {
    SPAWN_REFUSED_FOR_THREADS.fetch_add(1, Ordering::Relaxed);
    serial_line(format_args!(
        "thread: spawn (system call {number}) refused with -EAGAIN: {refusal:?} (a process with threads does not \
         spawn while M3a keeps the slot tables shared; ADR-0085, decision 3)"
    ));
    (-EAGAIN) as u64
}

/// 観測用のシリアルへ 1 行書く小さな補助（`crate::task::serial_line` と同じ作法。M3a。2026-10-14）。**ロガーも BKL も
/// 介さない**——システムコールの入口（BKL の内側。IF=0）から、スレッドの名指しの行を出すために置いた。
fn serial_line(args: core::fmt::Arguments) {
    use core::fmt::Write as _;
    let mut serial = common::machine::pc::open_direct_serial();
    let _ = writeln!(serial, "{args}");
}

/// `futex` の `op` から、`FUTEX_PRIVATE_FLAG`（128）と `FUTEX_CLOCK_REALTIME`（256）を外した命令の部分。
const FUTEX_CMD_MASK: u64 = 0x7f;
const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const FUTEX_WAIT_BITSET: u64 = 9;
const FUTEX_WAKE_BITSET: u64 = 10;
/// `FUTEX_*_BITSET` の「全部のビット」（`FUTEX_BITSET_MATCH_ANY`）。**受けるのはこれだけである**——musl の
/// `__timedwait` は `FUTEX_WAIT_BITSET` を絶対時刻の期限のために使い、ビットの組は必ず全部 1 である。
const FUTEX_BITSET_MATCH_ANY: u64 = 0xffff_ffff;

/// `futex` の求めをどう扱うか（`ADR-0081` の Addendum。2026-10-14）。**純粋な関数 [`classify_futex`] が分ける。**
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FutexRequest {
    /// `FUTEX_WAIT` か、ビットの組が全部 1 の `FUTEX_WAIT_BITSET`（期限は無し）。
    Wait,
    /// `FUTEX_WAKE` か、ビットの組が全部 1 の `FUTEX_WAKE_BITSET`。
    Wake,
    /// ここに無い形（期限つきの待ち、全部 1 でないビットの組、PI・robust・requeue 系）。`-ENOSYS`。
    Unsupported,
}

/// `futex(uaddr, op, val, timeout, uaddr2, val3)` の `op`・`timeout`・`val3` から、扱いを決める。
///
/// **`FUTEX_PRIVATE_FLAG` と `FUTEX_CLOCK_REALTIME` は見ない**（`ADR-0085` の決定 4。futex はプロセスの中だけなので、
/// private でないものも同じ扱いである）。**期限（`timeout` が 0 でない）は受けない**——`FUTEX_WAIT` の `timeout` は相対の
/// 時刻、`FUTEX_WAIT_BITSET` のそれは絶対の時刻で、どちらも `Wait::Timer` と組んで待つ形が要る（来たときの扱いは ADR）。
fn classify_futex(op: u64, timeout: u64, val3: u64) -> FutexRequest {
    match op & FUTEX_CMD_MASK {
        FUTEX_WAIT if timeout == 0 => FutexRequest::Wait,
        FUTEX_WAIT_BITSET
            if timeout == 0 && val3 & FUTEX_BITSET_MATCH_ANY == FUTEX_BITSET_MATCH_ANY =>
        {
            FutexRequest::Wait
        }
        FUTEX_WAKE => FutexRequest::Wake,
        FUTEX_WAKE_BITSET if val3 & FUTEX_BITSET_MATCH_ANY == FUTEX_BITSET_MATCH_ANY => {
            FutexRequest::Wake
        }
        _ => FutexRequest::Unsupported,
    }
}

/// `FUTEX_WAIT` で本当に眠った回数と、`FUTEX_WAKE` が起こした本数の累計（計測。2026-10-14）。**スレッドが 1 本だけの
/// 間は、どちらも 0 のままである**（眠る前に行き詰まりの判定で終わる）。
static FUTEX_SLEEPS: AtomicU64 = AtomicU64::new(0);
static FUTEX_WOKEN: AtomicU64 = AtomicU64::new(0);

/// `FUTEX_WAIT` で本当に眠った回数と、`FUTEX_WAKE` が起こした本数と、プロセスの終わりの印が起こした futex の待ちの本数
/// （`crate::task` の `wake_waiting_tasks_of_slot` が起こしたうちの futex の待ち。3-1b）の累計。
pub fn futex_counts() -> (u64, u64, u64) {
    (
        FUTEX_SLEEPS.load(Ordering::Relaxed),
        FUTEX_WOKEN.load(Ordering::Relaxed),
        crate::task::process_end_wakes(),
    )
}

/// `futex(uaddr, op, val, timeout, uaddr2, val3)`（2026-10-06。`ADR-0081`。**2026-10-14 の Addendum で、本当に待つ形にした**）。
///
/// - `FUTEX_WAKE`（と全部 1 の `FUTEX_WAKE_BITSET`）: 同じプロセス（スロット）で `uaddr` を待っているタスクを、多くても `val` 本
///   起こし、起こした本数を返す。待つ相手が居なければ 0。
/// - `FUTEX_WAIT`（と全部 1 の `FUTEX_WAIT_BITSET`。期限は無し）: `*uaddr` が `val` と違えば `-EAGAIN`（Linux と同じ。待たずに
///   戻る）。**同じなら、眠ると誰も起こせないか（[`crate::task::another_task_of_the_slot_could_wake`]）を見る**——
///   誰も起こせなければ**行き詰まり**で、今までどおりアドレスを控えてプロセスを終わらせる（終了状態は [`FUTEX_DEADLOCK_STATUS`]。
///   載せる側が判定の行に出す。行き詰まりを隠さない。**スレッドが 1 本だけのプロセスは必ずこれに当たる**）。起こしうる
///   タスクが居れば、`Wait::Futex`（スロットとアドレスの組）を欄に書き、BKL を解いて眠る。起こされたら 0 を返す——**空振りで
///   起こしてよい**（`ADR-0061`。futex の仕様でも偽の起こしは許され、呼ぶ側が値を見直す）。
/// - ほかの形（期限つき、全部 1 でないビットの組、PI・robust・requeue 系）は `-ENOSYS`（[`classify_futex`]）。
///
/// **値を確かめてから眠るまでは BKL の内側（IF=0）である**——`FUTEX_WAKE` も BKL の内側で欄を見るので、「値を見てから
/// `Waiting` にする」までに起こしが入ることは無い（`ADR-0085` の決定 4。`sys_read` と同じ形）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。`bkl` は今持っているガードであること。
#[inline(never)]
unsafe fn sys_futex(
    args: &[u64; 6],
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // `futex(uaddr, op, val, timeout, uaddr2, val3)`。`uaddr2` は requeue 系のもので、ここでは読まない。**局所を増やさない**
    // （`args` を直に読む）——この枠は、`futex` を打ったプログラムの遠征スタックの高水位にそのまま乗る。
    // **アドレスは 4 バイト境界**（Linux は `-EINVAL`）。
    if !args[0].is_multiple_of(4) {
        return (-EINVAL) as u64;
    }
    match classify_futex(args[1], args[3], args[5]) {
        // 破壊テスト (2026-10-15, futex-wake-dropped-test): 起こさずに 0 を返す。チャネルで待つ側が二度と起きず、
        // 送る側が join か recv で眠ると、行き詰まりの判定（起こしうるタスクが無い）で 137 になる。
        FutexRequest::Wake if cfg!(feature = "futex-wake-dropped-test") => 0,
        FutexRequest::Wake => wake_futex_waiters(
            crate::arch::x86_64::current_excursion_slot(),
            args[0],
            args[2],
        ),
        FutexRequest::Wait => {
            // SAFETY: 呼び出し元契約をそのまま渡す。
            let Some(bytes) =
                (unsafe { read_user_fixed::<4>(page_table_root, direct_map, args[0]) })
            else {
                return (-EFAULT) as u64;
            };
            if u64::from(u32::from_le_bytes(bytes)) != (args[2] & 0xffff_ffff) {
                return (-EAGAIN) as u64;
            }
            // **待つ場面である。** 起こしうる者が居なければ、行き詰まりとして終わらせる（今までどおり）。
            if !crate::task::another_task_of_the_slot_could_wake(
                crate::arch::x86_64::current_excursion_slot(),
            ) {
                end_process_on_futex_deadlock(args[0]);
                return 0;
            }
            match sleep_on_futex(crate::arch::x86_64::current_excursion_slot(), args[0], bkl) {
                Woke::Woken => 0,
                Woke::ProcessEnded => (-EINTR) as u64,
            }
        }
        FutexRequest::Unsupported => (-ENOSYS) as u64,
    }
}

/// `FUTEX_WAIT` の行き詰まり——アドレスを控え、137 でプロセスを終わらせる印を立てる（`ADR-0081` の決定 3。載せる側が
/// `futex:` の行に出す）。**別の関数にしてあるのは、`sys_futex` の枠を広げないため。**
#[inline(never)]
#[cold]
fn end_process_on_futex_deadlock(uaddr: u64) {
    crate::task::report_user_ring_for_futex_deadlock(
        crate::arch::x86_64::current_excursion_slot(),
        uaddr,
    );
    let state = state();
    state.futex_deadlock_address.store(uaddr, Ordering::SeqCst);
    state
        .process_exit_status
        .store(FUTEX_DEADLOCK_STATUS, Ordering::SeqCst);
    mark_process_exited();
}

/// `FUTEX_WAKE` の本体——同じプロセス（スロット）で `uaddr` を待つタスクを、多くても `limit` 本起こす。**別の関数に
/// してあるのは、`sys_futex` の枠を広げないため**（キーの一時値。あちらの枠は、`futex` を打ったプログラムの遠征スタックの
/// 高水位にそのまま乗る）。
#[inline(never)]
fn wake_futex_waiters(slot: usize, uaddr: u64, limit: u64) -> u64 {
    let woken = crate::task::wake_up_to_tasks_waiting_on(
        // **キーのスロットは `u8` で持つ**（`Wait` の大きさを増やさないため。スロットは 2 つ）。
        crate::task::Wait::Futex {
            slot: slot as u8,
            address: uaddr,
        },
        limit as usize,
    );
    FUTEX_WOKEN.fetch_add(woken as u64, Ordering::Relaxed);
    woken as u64
}

/// `FUTEX_WAIT` の眠る本体——キーを欄に書き、BKL を解いて譲り、起こされたら BKL を取り直す。**別の関数にしてあるのは
/// [`wake_futex_waiters`] と同じ理由**（行き詰まりで終わる道しか通らないプログラムの高水位に、眠る道の枠を乗せない）。
#[inline(never)]
fn sleep_on_futex(slot: usize, uaddr: u64, bkl: &mut Option<crate::bkl::BklGuard>) -> Woke {
    FUTEX_SLEEPS.fetch_add(1, Ordering::Relaxed);
    sleep_released(
        crate::task::WaitSet::single(crate::task::Wait::Futex {
            slot: slot as u8,
            address: uaddr,
        }),
        bkl,
    )
}

/// `FUTEX_WAIT` で待つ場面になったプロセスの終了状態（2026-10-06）。**128 + 9（`SIGKILL`）**——シェルが「シグナルで
/// 終わった」と見せる値で、`exit` が返しうる 0 から 255 の値とは、判定の行の文言で区別する。
pub const FUTEX_DEADLOCK_STATUS: u64 = 137;

/// `flock(fd, operation)`（`ADR-0087` の決定 4。2026-10-16）。本体は `crate::flock`。
///
/// - `LOCK_SH`・`LOCK_EX`: 衝突が無ければその場で取る（同じ持ち主の取り直しも）。衝突したら、`LOCK_NB` なら
///   `-EWOULDBLOCK`（`-EAGAIN`）、無ければ `Wait::FileLock` で眠って取り直す。表が尽きれば `-ENOLCK`。
/// - `LOCK_UN`: 放す。持っていなくても 0。
/// - 普通のファイル以外は `-EINVAL`（Linux はソケットやパイプにも付けられるが、要る利用者が居ない）。
///
/// **眠るときは BKL を解く**（[`sleep_on_futex`] と同じ形。キーと `Waiting` を書くまでは BKL の内側である）。
#[inline(never)]
fn sys_flock(fd: u64, operation: u64, bkl: &mut Option<crate::bkl::BklGuard>) -> u64 {
    use crate::flock::{Outcome, LOCK_EX, LOCK_NB, LOCK_SH, LOCK_UN};
    let nonblocking = operation & LOCK_NB != 0;
    let exclusive = match operation & !LOCK_NB {
        LOCK_SH => false,
        LOCK_EX => true,
        LOCK_UN => {
            return crate::vfs::with_current_files(|files| match files.get_mut(fd as usize) {
                Ok(crate::vfs::File::Regular { lock, .. }) => {
                    crate::flock::release(*lock);
                    *lock = 0;
                    0
                }
                Ok(_) => (-EINVAL) as u64,
                Err(error) => (-errno_for_file_table(error)) as u64,
            });
        }
        _ => return (-EINVAL) as u64,
    };
    loop {
        let attempt = crate::vfs::with_current_files(|files| match files.get_mut(fd as usize) {
            Ok(crate::vfs::File::Regular { inode, lock, .. }) => {
                let number = inode.number();
                let outcome = crate::flock::acquire(number, exclusive, *lock);
                if let Outcome::Acquired(token) = outcome {
                    *lock = token;
                }
                Ok((number, outcome))
            }
            Ok(_) => Err((-EINVAL) as u64),
            Err(error) => Err((-errno_for_file_table(error)) as u64),
        });
        match attempt {
            Err(errno) => return errno,
            Ok((_, Outcome::Acquired(_))) => return 0,
            Ok((_, Outcome::NoRoom)) => return (-ENOLCK) as u64,
            Ok((inode, Outcome::Conflict)) => {
                if nonblocking {
                    return (-EAGAIN) as u64;
                }
                if sleep_released(
                    crate::task::WaitSet::single(crate::task::Wait::FileLock { inode }),
                    bkl,
                ) == Woke::ProcessEnded
                {
                    return (-EINTR) as u64;
                }
            }
        }
    }
}

/// `prlimit64` の資源の番号（`asm-generic/resource.h`）。
const RLIMIT_STACK: u64 = 3;
const RLIMIT_NOFILE: u64 = 7;
/// `RLIM64_INFINITY`。
const RLIM_INFINITY: u64 = u64::MAX;
/// `RLIMIT_STACK` の `rlim_cur`（8 MiB。Linux の既定と同じ値を答える。実際のスタックは配置が決める——
/// `crate::userland::ProcessLayout`）。
const STACK_LIMIT_ANSWER: u64 = 8 * 1024 * 1024;

/// `prlimit64(pid, resource, new, old)`（2026-10-06）。**問い合わせだけを受ける。**
///
/// `pid` は 0（自分）か [`THE_ONLY_TID`]。`new` を渡す求め（上限を変える）は `-EPERM`——変える意味の在る上限が無い。
/// 答えるのは `RLIMIT_STACK`（8 MiB・無限）と `RLIMIT_NOFILE`（fd の表の大きさ）で、ほかは `-EINVAL`。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。
#[inline(never)]
unsafe fn sys_prlimit64(
    pid: u64,
    resource: u64,
    new_limit: u64,
    old_limit: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    if pid != 0 && pid != THE_ONLY_TID {
        return (-ESRCH) as u64;
    }
    if new_limit != 0 {
        return (-EPERM) as u64;
    }
    let (current, max) = match resource {
        RLIMIT_STACK => (STACK_LIMIT_ANSWER, RLIM_INFINITY),
        RLIMIT_NOFILE => (
            crate::vfs::MAX_OPEN_FILES as u64,
            crate::vfs::MAX_OPEN_FILES as u64,
        ),
        _ => return (-EINVAL) as u64,
    };
    if old_limit != 0 {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&current.to_le_bytes());
        bytes[8..].copy_from_slice(&max.to_le_bytes());
        // SAFETY: 呼び出し元契約をそのまま渡す。
        if !unsafe { write_user_fixed(page_table_root, direct_map, old_limit, &bytes) } {
            return (-EFAULT) as u64;
        }
    }
    0
}

/// 1 回の `getrandom` で書く長さの上限。Linux は長い要求を途中で切って返してよい（呼ぶ側は足りない分を呼び直す）。
const GETRANDOM_MAX: u64 = 256;

/// `getrandom(buf, len, flags)`（2026-10-06。`flags` の確かめは 2026-10-22 に Linux にそろえた。`ADR-0081` の Addendum）。
/// **`AT_RANDOM` と同じ出所の 16 バイトを並べて書く。暗号に使える値ではない**（`crate::arch::x86_64::random` の doc）。
///
/// # `flags` が 0 でも待たない
///
/// Linux の `flags` 0 と `GRND_RANDOM` は、CRNG が種を得る（`crng_ready`）まで待ち、それから暗号に使える値を返す。ZeikOS の出所は
/// エントロピーをためる所を持たず、`RDRAND` か TSC からその場で値を作るので、いつでも待たずに出せる。**言えるのは「待たずに出せる」
/// ことだけで、`crng_ready` が約束する暗号の強さは無い**（`docs/deferred-decisions.md` の「`AT_RANDOM`の16バイトが、暗号に使える
/// 乱数ではない」の行）。だから、どの `flags` でも待たず、`GRND_NONBLOCK` でも `-EAGAIN` を返さない。
///
/// # 確かめの順（Linux の `drivers/char/random.c` の `getrandom` と同じ）
///
/// 1. `flags` は `unsigned int` として読む（上の 32 ビットは見ない）。知らないビットは `-EINVAL`。
/// 2. `GRND_INSECURE | GRND_RANDOM` は `-EINVAL`（暗号の強さが要らない形と、待つ形を同時に頼んでいる）。
/// 3. 準備を待つ段は無い（上の節）。
/// 4. 書き先を確かめる（だめなら `-EFAULT`）。長さ 0 は、どのアドレスでも 0 を返す。
/// 5. 書く。**Linux との差**: 書き先の途中から書けないとき、Linux は書けたバイト数を返し、ZeikOS は先に全体を確かめて `-EFAULT`
///    を返す。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。
#[inline(never)]
unsafe fn sys_getrandom(
    buf: u64,
    len: u64,
    flags: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let flags = flags as u32;
    if flags & !(GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE) != 0 {
        return (-EINVAL) as u64;
    }
    if flags & (GRND_INSECURE | GRND_RANDOM) == (GRND_INSECURE | GRND_RANDOM) {
        return (-EINVAL) as u64;
    }
    let len = len.min(GETRANDOM_MAX);
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let Some(slice) =
        (unsafe { validate_user_range_for_write(page_table_root, direct_map, buf, len) })
    else {
        return (-EFAULT) as u64;
    };
    let mut written = 0u64;
    while written < len {
        let (bytes, _) = crate::arch::x86_64::weak_random_bytes();
        let take = (len - written).min(bytes.len() as u64) as usize;
        // SAFETY: slice は検証済みで、`written + take <= len` である。
        if unsafe { copy_to_user(&slice, written, &bytes[..take]) } != take {
            return (-EFAULT) as u64;
        }
        written += take as u64;
    }
    written
}

/// `struct utsname` の 1 欄の長さ（`__NEW_UTS_LEN + 1`）。6 欄で 390 バイト。
const UTSNAME_FIELD: usize = 65;
/// `uname` が答える値（2026-10-06。`ADR-0081`）。**`sysname` は `Linux`、`release` は Linux の版の形**——Linux と完全互換の
/// 方針（`ADR-0074`）で、libc はこの 2 つを見て振る舞いを選ぶ（glibc は `release` の数字でカーネルの版を確かめる）。
/// `version` にこの OS の名前を置く。
const UTSNAME_FIELDS: [&[u8]; 6] = [
    b"Linux",
    b"zeikos",
    b"6.1.0-zeikos",
    b"#1 ZeikOS",
    b"x86_64",
    b"(none)",
];

/// `uname(buf)`（2026-10-06）。**欄を 1 つずつ書く**（390 バイトの控えを遠征スタックに置かない）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。
#[inline(never)]
unsafe fn sys_uname(buf: u64, page_table_root: PhysAddr, direct_map: DirectMap) -> u64 {
    let total = (UTSNAME_FIELD * UTSNAME_FIELDS.len()) as u64;
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let Some(slice) =
        (unsafe { validate_user_range_for_write(page_table_root, direct_map, buf, total) })
    else {
        return (-EFAULT) as u64;
    };
    for (index, value) in UTSNAME_FIELDS.iter().enumerate() {
        let mut field = [0u8; UTSNAME_FIELD];
        field[..value.len()].copy_from_slice(value);
        // SAFETY: slice は検証済みで、欄は範囲の中に収まる。
        if unsafe { copy_to_user(&slice, (index * UTSNAME_FIELD) as u64, &field) } != UTSNAME_FIELD
        {
            return (-EFAULT) as u64;
        }
    }
    0
}

/// [`SYS_GETCWD`] の本体（2026-11-02）。**作業ディレクトリはいつも `/` である**（`ADR-0043` の Addendum。`chdir` は持たない）。
///
/// 答え方は Linux の `getcwd`（`fs/d_path.c`）と同じ順である。WSL で、作業ディレクトリを `/` にして生の呼び出しで測った。
///
/// - 置き場の大きさ `size` が、名前と NUL（2 バイト）に足りなければ `-ERANGE`。置き場のアドレスは見ない（0 と 1 のとき）。
/// - 足りれば、置き場の 2 バイトが書けるかを確かめ、書けなければ `-EFAULT`（NULL も）。
/// - 書けたら `/` と NUL を書き、2（NUL を含む長さ）を返す。置き場の残りは書かない。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn getcwd_from_ring3(
    buf: u64,
    size: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    const CWD: &[u8] = b"/\0";
    if size < CWD.len() as u64 {
        return (-ERANGE) as u64;
    }
    // SAFETY: 呼び出し元契約による。
    let Some(slice) = (unsafe {
        validate_user_range_for_write(page_table_root, direct_map, buf, CWD.len() as u64)
    }) else {
        return (-EFAULT) as u64;
    };
    // SAFETY: 検証済みの 2 バイト。
    unsafe { copy_to_user(&slice, 0, CWD) };
    CWD.len() as u64
}

/// [`SYS_PIPE2`] と [`SYS_PIPE`] の本体（2026-11-04。`ADR-0063` の Addendum）。**パイプを 1 本作り、読み端と書き端を最小の空き fd に
/// 置いて、2 つの番号を `fds`（`int[2]`）へ書く。** パイプは、シェルの `|` と同じもの（`crate::pipe`）である。
///
/// # 確かめる順（Linux の `do_pipe2` と `__do_pipe_flags`）
///
/// 1. `flags` に `O_CLOEXEC` と `O_NONBLOCK` の外のビットがあれば `-EINVAL`。**Linux が受ける `O_DIRECT`（パケットのパイプ）と
///    `O_NOTIFICATION_PIPE`（watch queue）も断る**——受けて無視すると、読み書きの区切りが違う形で進む。断ったときは、名前のある
///    行を出す。
/// 2. パイプの表に空きが無ければ `-ENFILE`（Linux の `create_pipe_files` が返す値）。
/// 3. fd の表に空きが 2 つ無ければ `-EMFILE`。**作る前に見る**（`accept4` と同じ形。`ADR-0091` の 2026-11-03 の Addendum）。
/// 4. 作って 2 つの fd を置き、`fds` の 8 バイトが書けなければ、置いた 2 つを表から外し、端を閉じて `-EFAULT`（Linux も、作った
///    2 つを手放してから `-EFAULT` を返す）。
///
/// 見てから置くまで BKL を放さないので、間に空きが埋まることは無い。
///
/// 破壊テスト (2026-11-04, pipe2-efault-keeps-ends-test): `-EFAULT` のとき、置いた 2 つを表に残す（片付けない）。**確かめのイメージの
/// 書けない置き場への `pipe2` のたびに fd とパイプが減り、最小の空き fd が動く。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn pipe2_from_ring3(
    fds: u64,
    flags: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let unknown = flags & !(O_CLOEXEC | O_NONBLOCK);
    if unknown != 0 {
        report_pipe2_flags_refused(unknown);
        return (-EINVAL) as u64;
    }
    if !crate::pipe::has_free_slot() {
        return (-ENFILE) as u64;
    }
    if crate::vfs::with_current_files(|files| files.free_slots()) < 2 {
        return (-EMFILE) as u64;
    }
    let Some(pipe) = crate::pipe::create_pair() else {
        return (-ENFILE) as u64;
    };
    let nonblocking = flags & O_NONBLOCK != 0;
    let cloexec = flags & O_CLOEXEC != 0;
    let read_end = crate::vfs::File::PipeRead { pipe, nonblocking };
    let write_end = crate::vfs::File::PipeWrite { pipe, nonblocking };
    // **空きは上で見たので、置けないことは無い**（見てからここまで BKL を持ち続けている）。置けなければ、置けた分を外して端を閉じる。
    let placed = crate::vfs::with_current_files(|files| {
        let read = files.insert_with_cloexec(read_end, cloexec).ok();
        let write = files.insert_with_cloexec(write_end, cloexec).ok();
        (read, write)
    });
    let (Some(read_fd), Some(write_fd)) = placed else {
        close_pipe2_ends(placed);
        if placed.0.is_none() {
            read_end.release_end();
        }
        if placed.1.is_none() {
            write_end.release_end();
        }
        return (-EMFILE) as u64;
    };
    let mut pair = [0u8; 8];
    pair[..4].copy_from_slice(&(read_fd as i32).to_le_bytes());
    pair[4..].copy_from_slice(&(write_fd as i32).to_le_bytes());
    // SAFETY: 呼び出し元契約による。
    let Some(slice) =
        (unsafe { validate_user_range_for_write(page_table_root, direct_map, fds, 8) })
    else {
        if !cfg!(feature = "pipe2-efault-keeps-ends-test") {
            close_pipe2_ends((Some(read_fd), Some(write_fd)));
        }
        return (-EFAULT) as u64;
    };
    // SAFETY: 検証済みの 8 バイト。確かめてから BKL を放していない。
    unsafe { copy_to_user(&slice, 0, &pair) };
    0
}

/// `pipe2` が置いた fd を表から外し、端を閉じる（2026-11-04。`-EFAULT` と、置けなかったときの片付け）。**端は表の外で閉じる**
/// ——閉じると読み手と書き手を起こし、epoll の項目を外す。
fn close_pipe2_ends(placed: (Option<usize>, Option<usize>)) {
    for fd in [placed.0, placed.1].into_iter().flatten() {
        if let Ok(file) = crate::vfs::with_current_files(|files| files.remove(fd)) {
            file.release_end();
        }
    }
}

/// [`SYS_MREMAP`] の本体（2026-11-05。`ADR-0082` の Addendum）。**番号は知っているが、マッピングを動かさず、名前のある行を出して
/// `-ENOMEM` を返す。** Linux でも、伸ばせないときに返す答えである。musl の `realloc` は、これを受けて新しい領域へコピーする道へ落ちる
/// ので、呼び手の結果は変わらない（Seinas の壁紙が、大きな `Vec` を伸ばすときに打つ）。
///
/// 破壊テスト (2026-11-05, mremap-unknown-test): 番号を知らない形へ戻す（直す前の形）。**`--seinas-wallpaper-test` の判定
/// 「no_unknown_number」が、壁紙の 25 番で落ちる。**
#[cfg(not(feature = "mremap-unknown-test"))]
fn refuse_mremap(old_address: u64, old_size: u64, new_size: u64, flags: u64) -> u64 {
    serial_line(format_args!(
        "mremap-refused: {old_address:#x} from {old_size} to {new_size} byte(s), flags {flags:#x}; mappings do not move here, so \
         this mremap fails with ENOMEM"
    ));
    (-ENOMEM) as u64
}

/// [`SYS_PRCTL`] の本体（2026-11-05。`ADR-0081` の Addendum）。**`PR_SET_NAME` は受けて 0 を返し、名前は持たない。ほかは、名前のある行を
/// 出して `-EINVAL` を返す。** Seinas のコンポジタは、クライアントの片付けのスレッドを名前つきで作る（Rust の std が打つ。失敗は無視する）。
/// 名前を読むのは `/proc` と `PR_GET_NAME` だけで、どちらも無い。名前のアドレスは見ない（Linux は読めなければ `-EFAULT`）。
fn sys_prctl(option: u64) -> u64 {
    if option == PR_SET_NAME {
        return 0;
    }
    serial_line(format_args!(
        "prctl-refused: option {option} is not PR_SET_NAME; this prctl fails with EINVAL"
    ));
    (-EINVAL) as u64
}

/// `pipe2` が断ったフラグの行（2026-11-04）。
#[inline(never)]
#[cold]
fn report_pipe2_flags_refused(unknown: u64) {
    serial_line(format_args!(
        "pipe2-refused: flags {unknown:#x} are not O_CLOEXEC or O_NONBLOCK; O_DIRECT and O_NOTIFICATION_PIPE, which Linux \
         accepts, are refused too, so this pipe2 fails with EINVAL"
    ));
}

/// memfd の `read`・`write` で、1 回にコピーする大きさ（2026-11-30）。共有メモリの表のロックを持ってコピーするので、小さくしておく。
const MEMFD_CHUNK: usize = 256;

/// memfd の `read` の本体（2026-11-30）。**`offset` から読み、読んだ分だけ fd の位置を進める。** 大きさより先は読まない
/// （位置が大きさ以上なら 0 を返す。Linux と同じ）。待つことは無い。
///
/// **BKL を放さない**ので、書き先の確かめから書き終わりまで、範囲は変わらない。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn read_from_memfd(
    fd: u64,
    shm: u8,
    offset: u64,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    if count == 0 {
        return 0;
    }
    // **位置と長さの和が `off_t`（符号つき 64 ビット）を越えるなら `-EINVAL`**（2026-12-01。Linux の `rw_verify_area`）。
    if !memfd_range_fits(offset, count) {
        return (-EINVAL) as u64;
    }
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) =
        (unsafe { validate_user_range_for_write(page_table_root, direct_map, buf, count) })
    else {
        return (-EFAULT) as u64;
    };
    let mut chunk = [0u8; MEMFD_CHUNK];
    let mut done = 0u64;
    while done < count {
        let want = (count - done).min(MEMFD_CHUNK as u64) as usize;
        let Some(at) = offset.checked_add(done) else {
            break;
        };
        let Some(got) = crate::shm::read_at(shm, at, &mut chunk[..want]) else {
            return (-EBADF) as u64;
        };
        if got == 0 {
            break;
        }
        // SAFETY: `slice` は上で確かめた範囲で、確かめてから BKL を放していない。`done + got` は `count` を越えない。
        let written = unsafe { copy_to_user(&slice, done, &chunk[..got]) };
        done += written as u64;
        if got < want || written < got {
            break;
        }
    }
    advance_memfd_offset(fd, shm, offset.saturating_add(done));
    done
}

/// memfd の `write` の本体（2026-11-30）。**`offset` へ書き、書いた分だけ fd の位置を進める。** 終わりより先へ書くときは、
/// 先に `ftruncate` の道（[`ftruncate_from_ring3`]）で伸ばす（Linux の memfd も、書けば伸びる）。伸ばせなければ、その errno
/// （封の `-EPERM`、大きすぎの `-EFBIG`、足りない `-ENOMEM`）を返す。`F_SEAL_WRITE` か `F_SEAL_FUTURE_WRITE` の封が在れば
/// `-EPERM` で、伸ばすこともしない。
///
/// **伸ばす間は BKL を放して待つことが在る**ので、伸ばした後は fd の表から引き直す（2026-10-23 の決まり。待った後に、待つ前に
/// 読んだものを使わない）。fd が別の物に変わっていたら `-EBADF` を返す。
///
/// # 書けない置き場（2026-12-15）
///
/// **伸ばす前に、置き場の先頭から続けて読める長さを確かめ、その分だけ伸ばして書く**（Linux の `shmem_write_end` は、コピー
/// できた分だけ大きさを伸ばす）。全部が読めなければ、伸ばさずに `-EFAULT` を返す。以前は書く前に `count` の分を伸ばして
/// いたので、`-EFAULT` でも大きさが伸びたまま残り、途中から読めない置き場では 1 バイトも書かずに `-EFAULT` を返した。伸ばす
/// 間に置き場が外されたときは（ほかのスレッドの `munmap`）、書けた所までで止まる——そのときだけ、大きさは書いた所より先まで
/// 伸びたまま残る。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[allow(clippy::too_many_arguments)]
unsafe fn write_to_memfd(
    fd: u64,
    shm: u8,
    offset: u64,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if count == 0 {
        return 0;
    }
    if crate::shm::seals(shm).unwrap_or(0)
        & (crate::shm::F_SEAL_WRITE | crate::shm::F_SEAL_FUTURE_WRITE)
        != 0
    {
        return (-EPERM) as u64;
    }
    // **位置と長さの和が `off_t`（符号つき 64 ビット）を越えるなら `-EINVAL`**（2026-12-01。Linux の `rw_verify_area`。和は
    // u64 ではあふれないので、以前は伸ばしに行って `-EFBIG` だった）。
    if !memfd_range_fits(offset, count) {
        return (-EINVAL) as u64;
    }
    // **読める長さだけを書く**（上の「書けない置き場」）。大きさの上限を越える分は確かめない（伸ばす所で `-EFBIG` になる）。
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let count = unsafe {
        readable_prefix(
            page_table_root,
            direct_map,
            buf,
            count.min(MEMFD_WRITE_CHECK_LIMIT),
        )
    };
    if count == 0 {
        return (-EFAULT) as u64;
    }
    let end = offset + count;
    let Some(size) = crate::shm::size_of(shm) else {
        return (-EBADF) as u64;
    };
    let (shm, offset) = if end > size {
        let grown = set_memfd_size(fd, end, SizeChange::GrowOnly, bkl);
        if grown != 0 {
            return grown;
        }
        // **伸ばす間に待ったかもしれないので、fd の表から引き直す。**
        let again = crate::vfs::with_current_files(|files| {
            files
                .get(fd as usize)
                .ok()
                .and_then(crate::vfs::File::shm_parts)
        });
        match again {
            Some(pair) if pair.0 == shm => pair,
            _ => return (-EBADF) as u64,
        }
    } else {
        (shm, offset)
    };
    let mut chunk = [0u8; MEMFD_CHUNK];
    let mut done = 0u64;
    while done < count {
        let take = (count - done).min(MEMFD_CHUNK as u64);
        let Some(from) = buf.checked_add(done) else {
            return (-EFAULT) as u64;
        };
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        let Some(slice) = (unsafe { validate_user_range(page_table_root, direct_map, from, take) })
        else {
            if done == 0 {
                return (-EFAULT) as u64;
            }
            break;
        };
        // SAFETY: `slice` は直前に確かめた範囲で、確かめてから BKL を放していない。
        let read = unsafe { copy_from_user(&mut chunk[..take as usize], &slice) };
        match crate::shm::write_at(shm, offset + done, &chunk[..read]) {
            crate::shm::WriteOutcome::Written(written) => {
                done += written as u64;
                if written < read || read < take as usize {
                    break;
                }
            }
            crate::shm::WriteOutcome::Sealed => {
                if done == 0 {
                    return (-EPERM) as u64;
                }
                break;
            }
            crate::shm::WriteOutcome::NoShm => {
                if done == 0 {
                    return (-EBADF) as u64;
                }
                break;
            }
        }
    }
    advance_memfd_offset(fd, shm, offset.saturating_add(done));
    done
}

/// memfd の `write` が、伸ばす前に読めるかを確かめる長さの上限（2026-12-15）。共有メモリ 1 つの上限（16 MiB）より 1 ページ
/// 長くしてあるので、越える `write` は今までどおり伸ばす所で `-EFBIG` になる。巨大な `count` のページを全部たどらないための上限である。
const MEMFD_WRITE_CHECK_LIMIT: u64 =
    ((crate::shm::MAX_SHM_PAGES + 1) * crate::shm::PAGE_SIZE) as u64;

/// `buf` から `count` バイトのうち、先頭から続けて読める長さ（2026-12-15。ページの境で区切って確かめる）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn readable_prefix(
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    buf: u64,
    count: u64,
) -> u64 {
    let mut done = 0u64;
    while done < count {
        let Some(at) = buf.checked_add(done) else {
            break;
        };
        let page = crate::shm::PAGE_SIZE as u64;
        let take = (page - at % page).min(count - done);
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。確かめるだけで、読まない。
        if unsafe { validate_user_range(page_table_root, direct_map, at, take) }.is_none() {
            break;
        }
        done += take;
    }
    done
}

/// memfd の `read`・`write` の位置と長さの和が、`off_t`（符号つき 64 ビット）に収まるか（2026-12-01。純粋）。**収まらなければ
/// Linux は `-EINVAL` を返す**（`rw_verify_area`）。`lseek` は負の位置を断るので、位置は `i64::MAX` 以下である。
fn memfd_range_fits(offset: u64, count: u64) -> bool {
    offset
        .checked_add(count)
        .is_some_and(|end| end <= i64::MAX as u64)
}

/// memfd の fd の位置を `to` へ置く（2026-11-30）。**fd がまだ同じ共有メモリを指しているときだけ置く。**
fn advance_memfd_offset(fd: u64, shm: u8, to: u64) {
    crate::vfs::with_current_files(|files| {
        if let Ok(file) = files.get_mut(fd as usize) {
            if file.shm_parts().map(|(held, _)| held) == Some(shm) {
                file.seek_to(to);
            }
        }
    });
}

/// `readlink(path, buf, bufsiz)`（2026-10-06）。**答えるのは `/proc/self/exe` だけ**（Rust の `std` が、自分の実行ファイルの
/// 名前を求めて読む）。ext2 にシンボリックリンクはまだ無いので、ほかの道は `-EINVAL`（在るがリンクでない）か `-ENOENT`。
/// 返すのは、載せたときに控えた名前（`crate::process_state`）で、長ければ `bufsiz` で切る（Linux と同じ。NUL は付けない）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。
#[inline(never)]
unsafe fn sys_readlink(
    path: u64,
    buf: u64,
    bufsiz: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let mut name = [0u8; PATH_MAX];
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let len = match unsafe { copy_user_path(&mut name, path, page_table_root, direct_map) } {
        Ok(len) => len,
        Err(errno) => return (-errno) as u64,
    };
    if &name[..len] != b"/proc/self/exe" {
        return match crate::vfs::root_filesystem().and_then(|fs| fs.lookup(&name[..len])) {
            Ok(_) => (-EINVAL) as u64,
            Err(e) => (-errno_for_ext2(e)) as u64,
        };
    }
    let mut exec = [0u8; crate::process_state::EXEC_NAME_MAX];
    let exec_len = crate::process_state::with_current(|state| {
        let found = state.exec_name();
        exec[..found.len()].copy_from_slice(found);
        found.len()
    });
    let take = (exec_len as u64).min(bufsiz) as usize;
    // SAFETY: 同上。
    if !unsafe { write_user_fixed(page_table_root, direct_map, buf, &exec[..take]) } {
        return (-EFAULT) as u64;
    }
    take as u64
}

/// `fcntl` の `cmd`（`asm-generic/fcntl.h`）。
const F_DUPFD: u64 = 0;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const F_DUPFD_CLOEXEC: u64 = 1030;
const F_ADD_SEALS: u64 = 1033;
const F_GET_SEALS: u64 = 1034;

/// `fcntl(fd, cmd, arg)`（2026-10-06）。**fd の表の小物。**
///
/// - `F_GETFD`・`F_SETFD`: `FD_CLOEXEC` を fd の印に持って答える（2026-10-20。`exec` が無いので効き目は無い）。立つのは
///   `F_SETFD`・`F_DUPFD_CLOEXEC` と、作るときの `*_CLOEXEC`（`open`・`socket`・`accept4`・eventfd・timerfd・epoll・memfd・
///   `recvmsg` の `MSG_CMSG_CLOEXEC`）である（`ADR-0065` の 2026-10-20 の Addendum）。
/// - `F_GETFL`・`F_SETFL`: ソケットは待たない印（`O_NONBLOCK`）を持つ（2026-10-19）。問い合わせは `O_RDWR` に印を
///   足した値（Linux のソケットと同じ形）、設定は `O_NONBLOCK` のビットで印を立てるか下ろす。**ソケットの外は開いたときの
///   フラグを持たない**——問い合わせは 0、設定は受けて 0 で、`O_NONBLOCK` を立てる求めなら名前のある行を出す
///   （`nonblock-ignored:`）。
/// - `F_DUPFD`・`F_DUPFD_CLOEXEC`: 同じ `File` を、`arg` 以上の最小の空き番号へコピーする。**Regular は位置を共有しない**
///   （Linux は共有する。`File` が位置を持つため。`docs/deferred-decisions.md`）。
/// - `F_ADD_SEALS`・`F_GET_SEALS`: 共有メモリにだけ（ほかは `-EINVAL`）。封のビットを持って答える（2026-10-20）——知らない
///   ビットは `-EINVAL`、`F_SEAL_SEAL` の後は `-EPERM`。**効き目はまだ無い**（縮める・伸ばす `ftruncate` と書ける `mmap` を
///   断る形は、2 回目の `ftruncate` とマッピングの数を持つ段で入る）。
/// - 知らない `cmd` は `-EINVAL`。無い fd は `-EBADF`。
fn sys_fcntl(fd: u64, cmd: u64, arg: u64) -> u64 {
    let fd = fd as usize;
    match cmd {
        F_GETFD => crate::vfs::with_current_files(|files| match files.cloexec(fd) {
            Ok(on) => {
                if on {
                    FD_CLOEXEC
                } else {
                    0
                }
            }
            Err(error) => (-errno_for_file_table(error)) as u64,
        }),
        F_SETFD => crate::vfs::with_current_files(|files| {
            match files.set_cloexec(fd, arg & FD_CLOEXEC != 0) {
                Ok(()) => 0,
                Err(error) => (-errno_for_file_table(error)) as u64,
            }
        }),
        // **パイプの端は、読み端が `O_RDONLY`、書き端が `O_WRONLY` である**（2026-11-04。Linux の `create_pipe_files` が開く向き）。
        F_GETFL => crate::vfs::with_current_files(|files| match files.get(fd) {
            Ok(file) => {
                let access = match file {
                    crate::vfs::File::PipeRead { .. } => O_RDONLY,
                    crate::vfs::File::PipeWrite { .. } => O_WRONLY,
                    _ => O_RDWR,
                };
                match file.nonblocking() {
                    Some(true) => access | O_NONBLOCK,
                    Some(false) => access,
                    None => 0,
                }
            }
            Err(error) => (-errno_for_file_table(error)) as u64,
        }),
        F_SETFL => set_nonblocking_of(
            fd as u64,
            arg & O_NONBLOCK != 0,
            "fcntl(F_SETFL, O_NONBLOCK)",
        ),
        F_DUPFD | F_DUPFD_CLOEXEC => crate::vfs::with_current_files(|files| {
            // **コピーは [`crate::vfs::File::duplicate`] が作る**——`flock` のロックは渡さず（`ADR-0087`。コピーは別の
            // 持ち主。Linux は open file description を共有するので違う——Seinas は dup しない）、eventfd は参照を足す。
            let copy = match files.get(fd) {
                Ok(file) => file.duplicate(),
                Err(error) => return (-errno_for_file_table(error)) as u64,
            };
            // **`F_DUPFD_CLOEXEC` のコピーは印を立てる**（2026-10-20。`F_DUPFD` のコピーは印を持たない。Linux と同じ）。
            match files.insert_at_or_above_with_cloexec(copy, arg as usize, cmd == F_DUPFD_CLOEXEC)
            {
                Ok(new_fd) => new_fd as u64,
                Err(error) => {
                    // **置けなかったコピーの、足した数を戻す**（2026-10-22 からパイプとソケットの端・listener・共有メモリも数える）。
                    copy.undo_duplicate();
                    (-errno_for_file_table(error)) as u64
                }
            }
        }),
        F_ADD_SEALS | F_GET_SEALS => {
            let shm = crate::vfs::with_current_files(|files| match files.get(fd) {
                Ok(crate::vfs::File::Shm { shm, .. }) => Ok(*shm),
                Ok(_) => Err((-EINVAL) as u64),
                Err(error) => Err((-errno_for_file_table(error)) as u64),
            });
            let shm = match shm {
                Ok(shm) => shm,
                Err(errno) => return errno,
            };
            if cmd == F_GET_SEALS {
                return crate::shm::seals(shm).map_or((-EINVAL) as u64, u64::from);
            }
            // Linux は `arg` を `unsigned int` として読む。
            match crate::shm::add_seals(shm, arg as u32) {
                None => (-EINVAL) as u64,
                Some(Ok(_)) => 0,
                Some(Err(crate::shm::SealError::Unknown)) => (-EINVAL) as u64,
                Some(Err(crate::shm::SealError::Sealed)) => (-EPERM) as u64,
            }
        }
        _ => (-EINVAL) as u64,
    }
}

/// `fstat(fd, statbuf)`（2026-10-06）。**`stat` と同じ欄を、fd から埋める。**
///
/// - 開いたファイル: inode の値（`stat` と同じ）。
/// - 共有メモリ: 普通のファイル（`S_IFREG | 0o600`）で、据えた大きさ。
/// - ソケット: `S_IFSOCK | 0o777`。パイプ: `S_IFIFO | 0o600`。
/// - 端末・入力・画面: 文字装置（`S_IFCHR | 0o620`。Linux の `/dev/tty` の形）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が稼働中のテーブルのものであること。
#[inline(never)]
unsafe fn sys_fstat(
    fd: u64,
    statbuf: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    const S_IFREG: u32 = 0o100000;
    const S_IFCHR: u32 = 0o020000;
    const S_IFSOCK: u32 = 0o140000;
    const S_IFIFO: u32 = 0o010000;

    let found = crate::vfs::with_current_files(|files| files.get(fd as usize).copied());
    let stat = match found {
        Err(error) => return (-errno_for_file_table(error)) as u64,
        Ok(crate::vfs::File::Regular { inode, .. }) => Stat {
            ino: u64::from(inode.number()),
            nlink: u64::from(inode.links_count()),
            mode: u32::from(inode.mode()),
            size: inode.size(),
            blksize: 0,
            blocks: u64::from(inode.blocks_512()),
        },
        // **memfd は Linux と同じく `S_IFREG | 0o777`、`st_blksize` は 4096、`st_blocks` は持っているページの分**（2026-10-20。
        // 以前は `0o600` で、`st_blocks` はバイト数からの切り上げだった）。
        Ok(crate::vfs::File::Shm { shm, .. }) => {
            let size = crate::shm::size_of(shm).unwrap_or(0);
            Stat {
                ino: 0,
                nlink: 1,
                mode: S_IFREG | 0o777,
                size,
                blksize: crate::shm::PAGE_SIZE as u64,
                blocks: crate::shm::pages_for(size) as u64 * (crate::shm::PAGE_SIZE as u64 / 512),
            }
        }
        Ok(crate::vfs::File::Socket { .. }) => Stat {
            ino: 0,
            nlink: 1,
            mode: S_IFSOCK | 0o777,
            size: 0,
            blksize: 0,
            blocks: 0,
        },
        // **eventfd と timerfd は、種類のビットの無い 0600 で答える**（Linux の無名の inode と同じ形。2026-10-19）。
        Ok(crate::vfs::File::EventFd { .. })
        | Ok(crate::vfs::File::TimerFd { .. })
        | Ok(crate::vfs::File::Epoll { .. }) => Stat {
            ino: 0,
            nlink: 1,
            mode: 0o600,
            size: 0,
            blksize: 0,
            blocks: 0,
        },
        Ok(crate::vfs::File::PipeRead { .. }) | Ok(crate::vfs::File::PipeWrite { .. }) => Stat {
            ino: 0,
            nlink: 1,
            mode: S_IFIFO | 0o600,
            size: 0,
            blksize: 0,
            blocks: 0,
        },
        // 端末・入力・画面は、文字装置として答える。
        Ok(_) => Stat {
            ino: 0,
            nlink: 1,
            mode: S_IFCHR | 0o620,
            size: 0,
            blksize: 0,
            blocks: 0,
        },
    };
    let out = stat_bytes(&stat);
    // SAFETY: 呼び出し元契約をそのまま渡す。
    if !unsafe { write_user_fixed(page_table_root, direct_map, statbuf, &out) } {
        return (-EFAULT) as u64;
    }
    0
}

/// `arch_prctl` の本体（`sys_arch_prctl` から分けた。2026-10-06。中身は変えていない）。
fn sys_arch_prctl_body(
    code: u64,
    address: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let read = match code {
        ARCH_SET_FS => {
            return if crate::arch::x86_64::set_user_fs_base(address) {
                0
            } else {
                (-EPERM) as u64
            };
        }
        ARCH_SET_GS => {
            return if crate::arch::x86_64::set_user_gs_base(address) {
                0
            } else {
                (-EPERM) as u64
            };
        }
        ARCH_GET_FS => crate::arch::x86_64::user_fs_base(),
        ARCH_GET_GS => crate::arch::x86_64::user_gs_base(),
        _ => return (-EINVAL) as u64,
    };
    // **踏み込む前に検証する。**
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) =
        (unsafe { validate_user_range_for_write(page_table_root, direct_map, address, 8) })
    else {
        return (-EFAULT) as u64;
    };
    // SAFETY: slice は検証済みで、長さは 8 ちょうどである。
    unsafe { copy_to_user(&slice, 0, &read.to_le_bytes()) };
    0
}

/// `nanosleep` が待ちに入った回数（W2-d+ の計測）。
static TIMER_WAITS: AtomicU64 = AtomicU64::new(0);

/// 眠った側が、起こされた時点でまだ締切に届いていなかった回数（W2-d+ の計測）。
///
/// **本番では 0 である**——**起こすのはタイマで、締切を過ぎてから起こす。**
/// **0 でなければ、誰かが締切より前に起こした**（合図を取り違えた起こし、または締切を
/// 見ないタイマ）。**眠った側は待ち直すので、所要には出ない**——**ここでしか見えない。**
static EARLY_TIMER_WAKES: AtomicU64 = AtomicU64::new(0);

/// `nanosleep` が待ちに入った回数（W2-d+）。
pub fn timer_waits() -> u64 {
    TIMER_WAITS.load(Ordering::Relaxed)
}

/// 締切より前に起こされた回数（W2-d+）。
pub fn early_timer_wakes() -> u64 {
    EARLY_TIMER_WAKES.load(Ordering::Relaxed)
}

/// `nanosleep`（W2-d+。`ADR-0062`）。**締切まで `Waiting(Timer)` で眠る。**
///
/// # `rem` には書かない
///
/// **Linux が `rem` へ書くのは、シグナルで割り込まれて `EINTR` を返すときだけである。**
/// **ZeikOS にシグナルは無い**ので、**割り込まれて戻る道が無い。** **受け取って読まない。**
///
/// # 待ち方は `read(0)` と同じ踊りである
///
/// **欄を `Waiting` にし、BKL を解いて譲り、起きたら取り直す**（`wait_for_keyboard`）。
/// **呼ばれるのは IF=0 の文脈なので、「欄を変えてから譲る」までにタイマは入らない**
/// ——**ウィンドウは構造で閉じている**（W2-c-2 で実測した理由と同じ）。
///
/// # 上限は置かない
///
/// **締切は呼び手が求めた長さであって、安全網ではない**（`ADR-0061`）。
///
/// # 早く起こされたら待ち直す
///
/// **起きたら締切を見直す。** **届いていなければ数えて、また眠る**——**眠る長さは
/// 求めた長さより短くならない。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_nanosleep(
    req: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) =
        (unsafe { validate_user_range(page_table_root, direct_map, req, TIMESPEC_LEN as u64) })
    else {
        return (-EFAULT) as u64;
    };
    let mut raw = [0u8; TIMESPEC_LEN];
    // SAFETY: slice は検証済みで、長さは TIMESPEC_LEN ちょうどである。
    unsafe { copy_from_user(&mut raw, &slice) };
    // **欄から値へ変換するのは abi の `parse_timespec` で、値の範囲を見るのはここである**（`common::time`）。
    let request = parse_timespec(&raw);

    let hz = u64::from(crate::machine::pc::timer_frequency_hz());
    let Ok(ticks) = common::time::ticks_for_duration(request.sec, request.nsec, hz) else {
        return (-EINVAL) as u64;
    };
    let deadline = crate::arch::x86_64::monotonic_ticks().saturating_add(ticks);
    match sleep_until_ticks(deadline, bkl) {
        Woke::Woken => 0,
        Woke::ProcessEnded => (-EINTR) as u64,
    }
}

/// タイマのティック `deadline` まで眠る（`nanosleep`・`clock_nanosleep` の本体。2026-10-07 に分けた）。**BKL を解いて譲り、
/// 起きたら取り直す。** 早く起きたら数えて、もう 1 度眠る。
fn sleep_until_ticks(deadline: u64, bkl: &mut Option<crate::bkl::BklGuard>) -> Woke {
    while crate::arch::x86_64::monotonic_ticks() < deadline {
        TIMER_WAITS.fetch_add(1, Ordering::Relaxed);
        // **プロセスの終わりの印で戻ったら、数えずに戻る**（[`sleep_released`]。2026-10-20）。
        if sleep_released(
            crate::task::WaitSet::single(crate::task::Wait::Timer { deadline }),
            bkl,
        ) == Woke::ProcessEnded
        {
            return Woke::ProcessEnded;
        }
        if crate::arch::x86_64::monotonic_ticks() < deadline {
            EARLY_TIMER_WAKES.fetch_add(1, Ordering::Relaxed);
        }
    }
    Woke::Woken
}

/// アロケータが借りられないときに待つ上限（タイマのティック。2026-10-08）。100 Hz で 1 秒である。
const ALLOCATOR_WAIT_LIMIT_TICKS: u64 = 100;

/// [`borrow_allocator`] が、借りられずにティック 1 つ眠った回数（2026-10-08）。
static ALLOCATOR_WAITS: AtomicU64 = AtomicU64::new(0);
/// [`borrow_allocator`] が、上限まで待っても借りられずに諦めた回数（2026-10-08）。
static ALLOCATOR_GAVE_UP: AtomicU64 = AtomicU64::new(0);

/// 借りられずに眠った回数と、諦めた回数（2026-10-08。プロセスの終わりの行に、増えた分を出す）。
pub fn allocator_waits() -> (u64, u64) {
    (
        ALLOCATOR_WAITS.load(Ordering::Relaxed),
        ALLOCATOR_GAVE_UP.load(Ordering::Relaxed),
    )
}

/// システムコールが状態（マッピングテーブル・ページテーブル・共有メモリの表）を変える前に、アロケータを借りる（2026-10-08）。
///
/// 借りられなければ、ティック 1 つずつ眠って待つ（`nanosleep` と同じに、BKL を解いて譲る）。**上限
/// （[`ALLOCATOR_WAIT_LIMIT_TICKS`]）まで待っても借りられなければ `None`**——呼び手は、何も変えずに失敗を返す。
///
/// **借りる前に、プロセスの状態（マッピングテーブル・ページテーブル・ヒープ・fd の表・共有メモリの表）を読まない。**
/// 借りられずに眠ると BKL を手放すので、眠る前に読んだ値は、起きたときには古いかもしれない（今は 1 プロセス 1 スレッドで
/// 害は無いが、スレッドが入ると、眠っている間に同じプロセスの別のスレッドがマッピングを変えうる）。**呼び手は、引数だけの
/// 確かめ（長さ・アラインメント・上限）の直後に借り、状態を読む確かめは借りた後に行う。**
///
/// 借りられないのは、ほかのタスクがアロケータを持ったまま譲ったときである。切り離して起動するスロットの読み込みは、IF=1 の
/// カーネルのタスクがアロケータを持ったまま進むので、ティックで前景のプロセスへ切り替わりうる（`crate::userland` の
/// `load_user_program_from`）。**Linux は、この形では失敗せずに待つ。** 待つ間はまだ何も変えていないので、眠っても状態は
/// 揃ったままである。
fn borrow_allocator(
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> Option<crate::frame_allocator::Loan> {
    borrow_allocator_counting(bkl).0
}

/// [`borrow_allocator`] の本体。**借りたもの（借りられなければ `None`）と、眠ったティックの数**を返す（2026-10-12）。
fn borrow_allocator_counting(
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> (Option<crate::frame_allocator::Loan>, u64) {
    let mut waited = 0;
    loop {
        if let Some(mut loan) = crate::frame_allocator::Loan::take() {
            // **返す途中の共有メモリのうち、世代が退いたものを先に返す**（2026-10-30）。アイドルの定常経路は、CPU が忙しい間は
            // 回らないので、アロケータを借りる所でも返す（印が無ければ何もしない）。
            if crate::shm::release_pending_exists() {
                crate::shm::release_retired_into(&mut loan);
            }
            return (Some(loan), waited);
        }
        if waited >= ALLOCATOR_WAIT_LIMIT_TICKS || bkl.is_none() {
            ALLOCATOR_GAVE_UP.fetch_add(1, Ordering::Relaxed);
            return (None, waited);
        }
        ALLOCATOR_WAITS.fetch_add(1, Ordering::Relaxed);
        waited += 1;
        // **プロセスの終わりの印が立ったら、借りずに戻る**（2026-10-20。断ったとは数えない）。
        if sleep_until_ticks(
            crate::arch::x86_64::monotonic_ticks().saturating_add(1),
            bkl,
        ) == Woke::ProcessEnded
        {
            return (None, waited);
        }
    }
}

/// `spawn` の入口が、アロケータを借りる（2026-10-12。`ADR-0084`）。**[`borrow_allocator`] と同じ形で待つ**（1 ティックずつ
/// 眠る。上限 [`ALLOCATOR_WAIT_LIMIT_TICKS`]）。**呼び手は、引数だけの確かめ（長さ・上限・コピー）の直後に呼び、stdin の
/// 予約と記録は、借りた後に読む。**
///
/// spawn の入口で待ったティックと諦めた回数は、別にも数える（[`spawn_allocator_waits`]。`pipe-test` が読む）。
///
/// 破壊テスト (2026-10-12, spawn-refuses-without-waiting-test): 待たずに 1 度だけ試す（直す前の形）。
fn borrow_allocator_for_spawn(
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> Option<crate::frame_allocator::Loan> {
    if cfg!(feature = "spawn-refuses-without-waiting-test") {
        let loan = crate::frame_allocator::Loan::take();
        if loan.is_none() {
            SPAWN_ALLOCATOR_GAVE_UP.fetch_add(1, Ordering::Relaxed);
        }
        return loan;
    }
    let (loan, waited) = borrow_allocator_counting(bkl);
    SPAWN_ALLOCATOR_WAIT_TICKS.fetch_add(waited, Ordering::Relaxed);
    if loan.is_none() {
        SPAWN_ALLOCATOR_GAVE_UP.fetch_add(1, Ordering::Relaxed);
    }
    loan
}

/// `spawn` の入口が、アロケータを待って眠ったティックの合計（2026-10-12）。
static SPAWN_ALLOCATOR_WAIT_TICKS: AtomicU64 = AtomicU64::new(0);
/// `spawn` の入口が、上限まで待っても借りられずに `-EAGAIN` を返した回数（2026-10-12）。
static SPAWN_ALLOCATOR_GAVE_UP: AtomicU64 = AtomicU64::new(0);

/// `spawn` の入口が、アロケータを待って眠ったティックの合計と、諦めた回数（2026-10-12。パイプの計測の行に出す）。
pub fn spawn_allocator_waits() -> (u64, u64) {
    (
        SPAWN_ALLOCATOR_WAIT_TICKS.load(Ordering::Relaxed),
        SPAWN_ALLOCATOR_GAVE_UP.load(Ordering::Relaxed),
    )
}

/// `clock_nanosleep` の `flags`——`req` を絶対の時刻として読む（`TIMER_ABSTIME`）。
const TIMER_ABSTIME: u64 = 1;

/// `clock_nanosleep(clockid, flags, req, rem)` の本体（2026-10-07。`ADR-0081` の続き）。**musl の `nanosleep` と Rust の
/// `std::thread::sleep` は、`nanosleep` ではなくこれを打つ**（Seinas の fbdev の裏側が、絵を出したまま待つのに使う。実測で
/// `-ENOSYS` が返り、`std` が止まった）。
///
/// - `flags` が 0: 相対。`nanosleep` と同じ（`CLOCK_REALTIME` でも `CLOCK_MONOTONIC` でも）。
/// - `flags` に `TIMER_ABSTIME`: `req` は `CLOCK_MONOTONIC` の絶対の時刻（`clock_gettime` と同じ、起動からのティックの時計）。
///   過ぎていれば眠らずに 0。**`CLOCK_REALTIME` の絶対は `-EINVAL` で、名前のある行を 1 行出す**（2026-10-20。壁の時計は
///   持つが、絶対の締切は打つものが無いので受けない。`ADR-0090`）。
/// - `rem` は書かない（割り込まれて早く戻る道が無い）。ほかの時計と知らないフラグは `-EINVAL`。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn sys_clock_nanosleep(
    clockid: u64,
    flags: u64,
    req: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    if clockid != CLOCK_MONOTONIC && clockid != CLOCK_REALTIME {
        return (-EINVAL) as u64;
    }
    if flags & !TIMER_ABSTIME != 0 {
        return (-EINVAL) as u64;
    }
    let absolute = flags & TIMER_ABSTIME != 0;
    if absolute && clockid == CLOCK_REALTIME {
        refuse_realtime_deadline("clock_nanosleep with TIMER_ABSTIME");
        return (-EINVAL) as u64;
    }
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) =
        (unsafe { validate_user_range(page_table_root, direct_map, req, TIMESPEC_LEN as u64) })
    else {
        return (-EFAULT) as u64;
    };
    let mut raw = [0u8; TIMESPEC_LEN];
    // SAFETY: `slice` は検証済みで、長さは TIMESPEC_LEN ちょうどである。
    unsafe { copy_from_user(&mut raw, &slice) };
    let request = parse_timespec(&raw);
    let hz = u64::from(crate::machine::pc::timer_frequency_hz());
    let Ok(ticks) = common::time::ticks_for_duration(request.sec, request.nsec, hz) else {
        return (-EINVAL) as u64;
    };
    let deadline = if absolute {
        ticks
    } else {
        crate::arch::x86_64::monotonic_ticks().saturating_add(ticks)
    };
    match sleep_until_ticks(deadline, bkl) {
        Woke::Woken => 0,
        Woke::ProcessEnded => (-EINTR) as u64,
    }
}

/// `stat(path, statbuf)` の本体（S10-b）。
///
/// # `fstat`（5）はまだ無い
///
/// あちらは fd を取る。**表の中の inode を返すだけなので実装は短いが、
/// 要ると分かってから足す**（S10-b の棚卸しの判断）。
///
/// **要ると分かった**（2026-10-04。`ADR-0074`）。Linux 向けに静的リンクした Wayland のクライアントは、起動の
/// 途中で `fstat` を呼ぶ（実測）。Linux のプログラムを動かす段で足す。
///
/// # 埋まる欄は 5 つで、残りは 0 である
///
/// ext2 の inode から埋まるのは `st_ino`・`st_nlink`・`st_mode`・`st_size`・
/// `st_blocks` である。**残りは 0 にする。**
///
/// **0 は未実装であって値ではない。** 内訳は次のとおりで、
/// **どれも「0 という値を持っている」のではない。**
///
/// - `st_dev` / `st_rdev`——**デバイス番号の体系が無い。** イメージは 1 つで、
///   `BlockDevice` の trait も引いていない（`docs/roadmap.md` の S10 の締め）
/// - `st_blksize`——**入出力の推奨単位という概念が無い。** ブロックサイズなら
///   `Ext2::block_size` で分かるが、**`st_blksize` はそれとは別の意味である**
///   ので、分かる値で埋めない
/// - `st_atim` / `st_mtim` / `st_ctim`——**イメージの時刻を 0 に潰してある。**
///   `kernel/build.rs` の `zero_image_timestamps` が superblock の 3 つと全 inode の
///   4 つを 0 で上書きしており、**`mke2fs` の出力を決定的にするための帰結である。**
///   **なぜ 0 なのかは、そこに 1 箇所ある**
/// - `st_uid` / `st_gid`——**利用者の概念が無い。** ext2 の inode は値を持っているが、
///   **その値を照合する相手がカーネルの側に無い**ので、持っていることにしない
///
/// # `st_blocks` の単位
///
/// **512 バイト単位である**（ブロックサイズ単位ではない）。**ext2 の `i_blocks` も
/// 同じ単位なので、そのままコピーする**（実測で確かめた。`common::ext2::Inode` の
/// `blocks_512` の doc）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_stat(
    path: u64,
    statbuf: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    let mut name = [0u8; PATH_MAX];
    // SAFETY: 呼び出し元契約をそのまま渡す。
    let len = match unsafe { copy_user_path(&mut name, path, page_table_root, direct_map) } {
        Ok(len) => len,
        Err(errno) => return (-errno) as u64,
    };

    // 破壊テスト (2026-11-02, stat-refuses-relative-test): `/` で始まらないパスを断る（直す前の形）。確かめのイメージ
    // （`wl-relative-path-rust`）の、相対パスの `stat` が `-EINVAL` になり、イメージが名指しの行を出して 91 で終わる。
    if cfg!(feature = "stat-refuses-relative-test") && name[..len].first() != Some(&b'/') {
        return (-EINVAL) as u64;
    }
    let fs = match crate::vfs::root_filesystem() {
        Ok(fs) => fs,
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };
    let inode = match fs.lookup(&name[..len]) {
        Ok(inode) => inode,
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };

    // **値はここで決め、`struct stat` の欄へ書くのは abi の `stat_bytes` に任せる**（`ADR-0071` の決定 1 の 2 で
    // 分けた。2026-09-30）。
    // 破壊テスト (S10-b, stat-blocks-in-bytes): `st_blocks` を 512 バイト単位ではなく
    // バイト数で書く。**単位の取り違えは値が「もっともらしい」ままなので、
    // 突き合わせる相手が無いと気づけない。** syscall-test の検算が検出する。
    #[cfg(not(feature = "syscall-test-stat-blocks-in-bytes"))]
    let blocks = u64::from(inode.blocks_512);
    #[cfg(feature = "syscall-test-stat-blocks-in-bytes")]
    let blocks = u64::from(inode.blocks_512) * 512;
    let out = stat_bytes(&Stat {
        ino: u64::from(inode.number),
        nlink: u64::from(inode.links_count),
        mode: u32::from(inode.mode),
        size: inode.size,
        blksize: 0,
        blocks,
    });

    // **踏み込む前に検証する。**
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) = (unsafe {
        validate_user_range_for_write(page_table_root, direct_map, statbuf, STAT_LEN as u64)
    }) else {
        return (-EFAULT) as u64;
    };
    // SAFETY: slice は検証済みで、長さは STAT_LEN ちょうどである。
    let written = unsafe { copy_to_user(&slice, 0, &out) };
    if written != STAT_LEN {
        return (-EFAULT) as u64;
    }
    0
}

/// `ioctl(fd, FIONBIO, &int)`（2026-10-19）。**`int` が 0 でなければ待たない印を立て、0 なら下ろす。**
///
/// **Rust の std の `set_nonblocking` が打つ**（wayland-server は listener にこれを掛ける）。ソケットの外は受けて無視し、
/// 立てる求めなら名前のある行を出す（[`set_nonblocking_of`]）。`int` を読めなければ `-EFAULT`。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
#[inline(never)]
unsafe fn fionbio_from_ring3(
    fd: u64,
    arg: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。`read_user_fixed` は範囲を確かめてから読み、
    // 読めなければ `None` を返す（`accept` の `addrlen` を読むのと同じ形）。
    let Some(bytes) = (unsafe { read_user_fixed::<4>(page_table_root, direct_map, arg) }) else {
        return (-EFAULT) as u64;
    };
    set_nonblocking_of(fd, i32::from_le_bytes(bytes) != 0, "ioctl(FIONBIO)")
}

/// `ioctl(fd, request, arg)`（e-1）。**端末の問い合わせだけを受ける。**
///
/// # 入口の方針——端末の問い合わせに限る
///
/// **`ioctl` は「何でも入る雑多な入口」である。** 最初の1つを入れる時点で
/// **何を入れ、何を入れないかを決めてある**——**受けるのは端末の問い合わせだけ**
/// で、**設定の変更（`termios` 相当・`TIOCSWINSZ`）は別の判断とする。**
/// **知らない要求は `-ENOTTY` で断る**ので、**入口が黙って広がることはない。**
/// **決定の記録は `docs/deferred-decisions.md` にある**（解禁のきっかけは
/// 「設定の変更を要求する利用者が来たとき」。**C の移植で必ず来る**）。
///
/// # 受けるのは `TIOCGWINSZ` だけである
///
/// **入口の方針は上の節にある**——端末の問い合わせに限り、
/// 設定の変更は別の判断とする。**知らない要求は `-ENOTTY` で断る。**
///
/// # 断り方は 3 つある
///
/// - **無い fd** → `-EBADF`（表が答える）
/// - **端末でない fd**（`open` で開いたファイル）→ `-ENOTTY`
/// - **知らない要求** → `-ENOTTY`
///
/// **Linux も端末でない fd と知らない要求に同じ `ENOTTY` を返す。**
///
/// # 画面が無いときは 0 を返し、欄を 0 で埋める
///
/// **前景のコンソールが据えられていない文脈がある**（起動シーケンスの検算）。
/// **そこは「端末だが大きさが無い」**——**シリアルだけの端末と同じ立場である。**
/// **Linux も、大きさを知らない端末には 0 を返す**（`ws_row` が 0）。
/// **呼ぶ側は 0 を確かめること。** **`-ENOTTY` にはしない**——
/// **端末ではあるので、嘘になる。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_ioctl(
    fd: u64,
    request: u64,
    arg: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    // **表を引いて端末かどうかを見る**（`sys_write` と同じ形。番号では分けない）。
    let is_terminal = match crate::vfs::with_current_files(|files| {
        files.get(fd as usize).map(|file| file.is_terminal())
    }) {
        Ok(is_terminal) => is_terminal,
        Err(e) => return (-errno_for_file_table(e)) as u64,
    };
    if !is_terminal {
        return (-ENOTTY) as u64;
    }
    match request {
        TIOCGWINSZ => {}
        // **溜まっているエラーを取り出す（ADR-0046）。**
        // SAFETY: 呼び出し元契約をそのまま渡す。
        TIOCZTAKE => return unsafe { ioctl_take_pending(arg, page_table_root, direct_map) },
        // **1 行をログへ出す（ADR-0046）。**
        // SAFETY: 同上。
        TIOCZLOG => return unsafe { ioctl_log_line(arg, page_table_root, direct_map) },
        _ => return (-ENOTTY) as u64,
    }

    // **値はここで決め、`struct winsize` の欄へ書くのは abi の `winsize_bytes` に任せる**（`ADR-0071` の決定 1 の 2 で
    // 分けた。2026-09-30）。**画面が無ければ、どの欄も 0 である。**
    let winsize = match crate::console::foreground_geometry() {
        Some((columns, rows, width, height)) => {
            // 破壊テスト (e-1, ioctl-winsize-swap): 行と桁を入れ替えて返す。
            // **どちらももっともらしい数のままなので、受けた側だけでは気づけない**
            // （`stat` の `st_blocks` を単位違いで返す破壊テストと同じ種類である）。
            // **画面は正方形ではない**（160x50。実測）ので、入れ替えれば必ず違う値になる。
            // **カーネルが自分の値を判定行に出しており、突き合わせが検出する。**
            #[cfg(feature = "ioctl-winsize-swap-test")]
            let (rows, columns) = (columns, rows);
            // **`u16` へ収める。** **越えることは無い**——桁も行もセルの数で、
            // 仮定する最大は 240x67 である（`kernel_main` の `MAX_TERMINAL_CELLS`）。
            Winsize {
                row: rows as u16,
                col: columns as u16,
                xpixel: width as u16,
                ypixel: height as u16,
            }
        }
        None => Winsize {
            row: 0,
            col: 0,
            xpixel: 0,
            ypixel: 0,
        },
    };
    let out = winsize_bytes(&winsize);

    // **踏み込む前に検証する。**
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) = (unsafe {
        validate_user_range_for_write(page_table_root, direct_map, arg, WINSIZE_LEN as u64)
    }) else {
        return (-EFAULT) as u64;
    };
    // SAFETY: slice は検証済みで、長さは WINSIZE_LEN ちょうどである。
    let written = unsafe { copy_to_user(&slice, 0, &out) };
    if written != WINSIZE_LEN {
        return (-EFAULT) as u64;
    }
    0
}

/// 溜まっているエラーを `ioctl` の形で返す（`TIOCZTAKE`。ADR-0046）。
///
/// **全画面のアプリが動く間、`fd 2`はカーネルが溜める。** **アプリが
/// これで取り出し、自分のエコーエリアへ描く**（ADR-0046）。
///
/// # 何を返すか
///
/// **`[0..2]` が長さ、`[2..4]` が捨てた数、`[4..]` が本文である。**
/// **取り出したら空になる**——**同じものを 2 度出さない。**
///
/// # 空で返るのが普通である
///
/// **アプリは毎周訊きに来る。** **溜まっていなければ長さ 0 で返る**ので、
/// **呼ぶ側は「0 なら何もしない」と書けばよい。** **`-ENOENT` にはしない**
/// ——**errno は異常のためのもので、これは異常ではない。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn ioctl_take_pending(arg: u64, page_table_root: PhysAddr, direct_map: DirectMap) -> u64 {
    let mut out = [0u8; ZDIAG_LEN];
    crate::console::take_pending(&mut out);

    // **踏み込む前に検証する。**
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) = (unsafe {
        validate_user_range_for_write(page_table_root, direct_map, arg, ZDIAG_LEN as u64)
    }) else {
        return (-EFAULT) as u64;
    };
    // SAFETY: slice は検証済みで、長さは ZDIAG_LEN ちょうどである。
    let written = unsafe { copy_to_user(&slice, 0, &out) };
    if written != ZDIAG_LEN {
        return (-EFAULT) as u64;
    }
    0
}

/// 1 行をログ（シリアル）へ出す（`TIOCZLOG`。ADR-0046）。
///
/// # 画面へは出さない
///
/// **これは診断の出口である。** **読み手はホスト側の判定で、その判定は
/// シリアルを読んでいる**（ADR-0046 の「線はどこに在るか」）。
/// **全画面のアプリの画面を、診断が壊してよい理由は無い。**
///
/// # 受ける形は `TIOCZTAKE` と同じ構造である
///
/// **`[0..2]` が長さ、`[4..]` が本文である。** **捨てた数の欄は読まない。**
/// **形を 1 つにしておくと、包む側（`userlib`）が 1 つの構造で済む。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn ioctl_log_line(arg: u64, page_table_root: PhysAddr, direct_map: DirectMap) -> u64 {
    // **踏み込む前に検証する。**
    // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
    let Some(slice) =
        (unsafe { validate_user_range(page_table_root, direct_map, arg, ZDIAG_LEN as u64) })
    else {
        return (-EFAULT) as u64;
    };
    let mut buf = [0u8; ZDIAG_LEN];
    // SAFETY: slice は検証済みで、長さは ZDIAG_LEN ちょうどである。
    let read = unsafe { copy_from_user(&mut buf, &slice) };
    if read != ZDIAG_LEN {
        return (-EFAULT) as u64;
    }
    let length = zdiag_text_len(&buf);
    if length > ZDIAG_LEN - ZDIAG_TEXT_OFFSET {
        return (-EINVAL) as u64;
    }

    let mut serial = common::machine::pc::Serial::primary();
    serial.init();
    for byte in &buf[ZDIAG_TEXT_OFFSET..ZDIAG_TEXT_OFFSET + length] {
        serial.write_byte(*byte);
    }

    // 破壊テスト (ADR-0046, stderr-on-screen-test): 診断を画面へも書く。
    // **ADR-0046 の前の振る舞いそのものである**——**カーソルの居る行の本文が
    // 診断行に化ける。** **`screen-window` が画面の行 0 を読んで検出する。**
    #[cfg(feature = "stderr-on-screen-test")]
    if crate::console::foreground_installed() {
        crate::console::write_foreground_bytes(&buf[ZDIAG_TEXT_OFFSET..ZDIAG_TEXT_OFFSET + length]);
    }

    0
}

/// ユーザー空間の NUL 終端のパスを、カーネルのバッファへコピーする（S10-b）。
///
/// 返るのは NUL を含まない長さである。
///
/// # ページごとに検証してから読む
///
/// **長さが先に分からないので、一度に検証できない。** そこで
/// **「今いるページの残り」を単位に検証しては読む**。**踏み込む前に検証するという
/// 契約は 1 バイトごとに保たれる。**
///
/// **上限は [`PATH_MAX`] である。** 越えたら `-ENAMETOOLONG` で、
/// **NUL が無い入力でも必ず止まる**（`common::ext2` の走査と同じ形で、
/// 進む量が正で上限が有限である）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn copy_user_path(
    dst: &mut [u8; PATH_MAX],
    path: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> Result<usize, i64> {
    /// ページの大きさ。**検証の単位である。**
    const PAGE: u64 = 0x1000;

    let mut copied = 0usize;
    while copied < PATH_MAX {
        let addr = path.checked_add(copied as u64).ok_or(EFAULT)?;
        // 今いるページの残り。**ページ境界を越えない単位で検証する。**
        let to_page_end = PAGE - (addr & (PAGE - 1));
        let chunk = to_page_end.min((PATH_MAX - copied) as u64);
        // SAFETY: 呼び出し元契約をそのまま渡す。
        let slice = unsafe { validate_user_range(page_table_root, direct_map, addr, chunk) }
            .ok_or(EFAULT)?;
        // SAFETY: slice は検証済み。dst の残りは chunk を収める。
        let read = unsafe { copy_from_user(&mut dst[copied..copied + chunk as usize], &slice) };
        if read == 0 {
            return Err(EFAULT);
        }
        for i in 0..read {
            if dst[copied + i] == 0 {
                return Ok(copied + i);
            }
        }
        copied += read;
    }
    Err(ENAMETOOLONG)
}

/// 端末からの `read` で 1 回にコピーする最大バイト数（S11-10）。
///
/// **カーネルスタックへ置く緩衝の大きさである。** 端末は溜まっている分しか
/// 返さないので、**大きくしても意味が無い**——**1 回の `read` で取り切れなければ、
/// 次の `read` が続きを取る。** 64 は `WRITE_BUF_LEN` と同じで、
/// **4096 バイトを越えないローカル配列の範囲である。**
pub const TERMINAL_READ_MAX: usize = 64;

/// 標準出力の fd（Linux と同じ 1）。
pub const STDOUT_FD: u64 = 1;
/// 標準エラー出力の fd（Linux と同じ 2）。
pub const STDERR_FD: u64 = 2;

/// `write(fd, buf, count)` の本体（S11-8）。
///
/// # 出力先を持たせた
///
/// **S11-7 まで、`write` は受け取ったバイト列を静的領域へ記録するだけだった。**
/// カーネル側の判定行がそれを読んで突き合わせる形で、**Ring 3 の出力はどこへも
/// 届いていなかった。** `hello` の "hello from ring 3" も、シリアルには出ていない。
///
/// **`ls` と `cat` を書くには、出力が届く先が要る。** 「印字するプログラム」は、
/// **印字が観測できて初めて意味を持つ。**
///
/// # シリアルへ出す。コンソールへは出さない
///
/// **シリアルは最優先の観測手段である**（`docs/architecture.md`）。
/// **コンソール（画面）へは出さない**——`deferred-decisions.md` の
/// 「コンソール / シリアルへの出力の多重化」が
/// **「出力するのはメインループだけ」という制約で運用する**と決めており、
/// **`dispatch` はメインループではない。** `Console` は `kernel_main` のローカルで、
/// lib からは届かない。**あの行の条件（前景プロセスの概念を設計する時点）を
/// 先取りしない。**
///
/// # fd を見る
///
/// **1 と 2 だけを受ける。** それ以外は `-EBADF` である。
///
/// **0/1/2 を予約する話とは別である。** `crate::vfs::FileTable` は
/// **0/1/2 を予約していない**ので、`open` は 0 番から返す。**衝突しないのは、
/// ファイルへ書く道がまだ無いからである**——`write` が表を引くことは一度も無い。
/// **`docs/roadmap.md` の「予約するか、シェルが自分で開くか」は、
/// ファイルへ書けるようになった時点（S12）で決める。**
///
/// # 長さの上限を外した
///
/// **[`WRITE_BUF_LEN`] を越えると `-EINVAL` を返していた。** あれは
/// **記録用の緩衝の大きさ**であって、`write` そのものの上限ではない。
/// **ページ単位に検証しては出す**ので、**カーネル側に長さぶんの緩衝は要らない。**
/// **記録は先頭 [`WRITE_BUF_LEN`] バイトだけ残す**——判定行が突き合わせるのは
/// そこまでである。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_write(
    fd: u64,
    buf: u64,
    count: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
    bkl: &mut Option<crate::bkl::BklGuard>,
) -> u64 {
    /// ページの大きさ。**検証の単位である。**
    const PAGE: u64 = 0x1000;

    // **番号ではなく、表の中身で分岐する（S11-10）。**
    //
    // **S11-8 では番号（1 と 2）を直に見ていた。** `crate::vfs::FileTable` が
    // 0 / 1 / 2 を端末として持つようになったので、**表を引いて端末かどうかを
    // 見る形にした。** **`open` が返した番号と衝突しない**——
    // あちらは 3 から返る。
    //
    // **ファイルへの書き込みはまだ無い**ので、端末でなければ `-EROFS` である
    // （読み取り専用のファイルシステム。`open` が書き込みを拒むのと同じ理由）。
    //
    // 破壊テスト (S11-8, write-ignores-fd): 表を引かず、何番でも出す。
    // **出力はそのまま現れるので、雑に見ると正しく動いているように見える。**
    // **見えないのは「開いていない番号が拒まれること」のほうである。**
    //
    // **エラーの出口かどうかも、ここで表から取る（ADR-0046）。**
    // **番号（2）で見ない**——**表の中身で分ける形をS11-10から続けている。**
    // **パイプの書き端（`ADR-0063` の (b3)）。** **端末と通常ファイルの手前で分かれる。**
    let pipe_write = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(|file| file.pipe_write_parts())
    });
    if let Some((pipe, nonblocking)) = pipe_write {
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        return unsafe {
            write_to_pipe(
                pipe,
                nonblocking,
                buf,
                count,
                page_table_root,
                direct_map,
                bkl,
            )
        };
    }

    // **eventfd**（2026-10-19）。
    let eventfd = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(crate::vfs::File::eventfd_parts)
    });
    if let Some((id, nonblocking)) = eventfd {
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        return unsafe {
            write_eventfd(
                id,
                nonblocking,
                buf,
                count,
                page_table_root,
                direct_map,
                bkl,
            )
        };
    }

    // **timerfd へは書けない**（2026-10-19。Linux と同じく `-EINVAL`）。
    if crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(crate::vfs::File::timerfd_parts)
    })
    .is_some()
    {
        return (-EINVAL) as u64;
    }

    // **epoll へは書けない**（2026-10-19。Linux と同じく `-EINVAL`）。
    if crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(crate::vfs::File::epoll_id)
    })
    .is_some()
    {
        return (-EINVAL) as u64;
    }

    // **ソケット（`ADR-0064`）。** **繋がっていなければ `-ENOTCONN`。** **待たない印が立っていれば待たない**（2026-10-19）。
    let socket = crate::vfs::with_current_files(|files| {
        files
            .get(fd as usize)
            .ok()
            .and_then(|file| Some((file.socket_state()?, file.socket_nonblocking()?)))
    });
    match socket {
        Some((crate::vfs::SocketState::Stream { conn, side }, nonblocking)) => {
            let wait = socket_call_waits(nonblocking, false);
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            return unsafe {
                write_to_socket(
                    StreamEnd { conn, side, wait },
                    buf,
                    count,
                    page_table_root,
                    direct_map,
                    bkl,
                )
            };
        }
        Some(_) => return (-ENOTCONN) as u64,
        None => {}
    }

    // **memfd へ書く**（2026-11-30）。以前は下の「端末でも、書きで開いたファイルでもない」へ落ちて `-EBADF` だった。
    //
    // 破壊テスト (2026-11-30, fd-kinds-fall-through-test): 分けない（直す前の形）。
    if !cfg!(feature = "fd-kinds-fall-through-test") {
        let memfd = crate::vfs::with_current_files(|files| {
            files
                .get(fd as usize)
                .ok()
                .and_then(crate::vfs::File::shm_parts)
        });
        if let Some((shm, offset)) = memfd {
            // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
            return unsafe {
                write_to_memfd(
                    fd,
                    shm,
                    offset,
                    buf,
                    count,
                    page_table_root,
                    direct_map,
                    bkl,
                )
            };
        }
    }
    #[cfg(not(feature = "write-ignores-fd"))]
    let errors = {
        let kind = crate::vfs::with_current_files(|files| {
            files.get(fd as usize).map(|file| {
                (
                    file.is_terminal(),
                    file.is_writable_file(),
                    file.inode().map(|inode| inode.number()),
                    file.is_error_terminal(),
                )
            })
        });
        match kind {
            // 端末。下のシリアル+画面の経路へ。
            Ok((true, _, _, errors)) => errors,
            // **書きで開いたファイル（zi-c。ADR-0037）。** 複製へ足して返る。
            Ok((false, true, Some(ino), _)) => {
                // SAFETY: 呼び出し元契約をそのまま渡す。
                return unsafe {
                    sys_write_to_file(fd, buf, count, ino, page_table_root, direct_map)
                };
            }
            // **読みで開いた fd への write は -EBADF である**（Linux の形。
            // ADR-0037。以前の -EROFS はファイルへ書く道が無い時代の値だった）。
            Ok((false, _, _, _)) => return (-EBADF) as u64,
            Err(e) => return (-errno_for_file_table(e)) as u64,
        }
    };
    // **表を引かない構成では、溜める判断もできない**（fd が何かを知らない）。
    #[cfg(feature = "write-ignores-fd")]
    let errors = false;

    // 破壊テスト (S11-9, write-half-only): 要求された長さの半分だけ書いて返す。
    //
    // **主張は「`write` は要求した長さを全部書く。書けなければ呼び出し側が
    // 繰り返す」である。** 短い書き込みが返るのは Linux でも起きるので、
    // **呼び出し側は戻り値を見て繰り返さなければならない**——
    // `kernel/userland/userlib.rs` の `write_all` がそうしている。
    //
    // **24 バイト以下は半分にしない。** 既存の 4 本（`hello` と `syscall-test` と
    // `fault-test` と `spawn-test`）は asm で直に `write` を呼んでおり、
    // **繰り返しを持たない。** あれらが使う最大の長さが 24 である。
    // **そこを半分にすると、`ls` と `cat` が起動される前に止まってしまい、
    // 繰り返しの経路が一度も通らない。**
    // **破壊テストの目的は 2 つある**——**短い書き込みが検出されること**（`syscall-test` の
    // 47 番、68 バイトの行）と、**繰り返しの経路が実際に通ること**（`ls` の
    // 30 バイトの一覧が 2 周で出る）。
    #[cfg(feature = "write-half-only")]
    let count = if count > 24 { count.div_ceil(2) } else { count };

    // **システムコールの回数を数える（PERF-b）。** **刻む前に 1 回だけである**
    // ——**刻んだ後の回数は `foreground_writes` が別に持つ。**
    crate::console::note_terminal_write();
    // **切り離して起動したスロットから端末へ書いた回数（`ADR-0063` の (b3) の計測）。**
    // **`a | b` の左は端末へ書かないはずである**——**判定が「0」を見る。**
    if crate::task::is_detached_slot(crate::arch::x86_64::current_excursion_slot()) {
        TERMINAL_WRITES_FROM_DETACHED.fetch_add(1, Ordering::Relaxed);
    }

    let mut serial = common::machine::pc::Serial::primary();
    serial.init();

    let mut recorded = [0u8; WRITE_BUF_LEN];
    let mut done = 0u64;
    while done < count {
        let addr = match buf.checked_add(done) {
            Some(addr) => addr,
            None => return (-EFAULT) as u64,
        };
        // **一度に扱う量は 3 つの min である。** ページの残り（検証の単位）、
        // 要求の残り、そして [`WRITE_BUF_LEN`]（スタックへ置ける緩衝の大きさ）。
        let to_page_end = PAGE - (addr & (PAGE - 1));
        let chunk = to_page_end.min(count - done).min(WRITE_BUF_LEN as u64);
        // **踏み込む前に検証する。** 検証済みトークンを得てから読む。
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        let Some(slice) =
            (unsafe { validate_user_range(page_table_root, direct_map, addr, chunk) })
        else {
            // **届いた分だけを返す。** 届いていないものを届いたことにしない。
            return if done == 0 { (-EFAULT) as u64 } else { done };
        };
        let mut kbuf = [0u8; WRITE_BUF_LEN];
        // SAFETY: slice は検証済み。dst は chunk を収める。
        let read = unsafe { copy_from_user(&mut kbuf[..chunk as usize], &slice) };
        if read == 0 {
            return if done == 0 { (-EFAULT) as u64 } else { done };
        }
        for byte in &kbuf[..read] {
            serial.write_byte(*byte);
        }

        // **画面へは BKL を解いてから書く（S12 前の対策）。**
        //
        // **1 行の描画と転送は 1 ティックの半分ほど掛かる**（実測は `console:` の
        // 判定行にある。TCG で 0.67 ティック）。**保持したまま書くと、その間
        // もう一方のコアがカーネルへ入れない。**
        //
        // **解く区間は最小である。** シリアルへの書き込みは保持したままでよい
        // （速く、既にそうなっている）ので、**画面へ書く呼び出しだけを外へ出す。**
        // **解いた区間で触るのは `Console` だけである**（`ADR-0023` の Addendum の
        // 数え上げに 6 つ目として足してある）。
        //
        // **`SYS_SPAWN` とは形が違う。** あちらは**解いたまま Ring 3 へ降り、
        // 戻ってから取り直す**。こちらは**解いて、書いて、その場で取り直す**。
        // 次に解く経路を作る人は、どちらの形かを先に決めること。
        //
        // **据えられていないときは解かない。** 画面へ書くものが無いので、
        // 解いて取り直す理由も無い（起動時の検算はこちらを通る）。
        //
        // **全画面のアプリが動く間、エラーは画面へ書かずに溜める（ADR-0046）。**
        // **描くのはアプリである**——取り出してエコーエリアへ出す
        // （`ioctl(TIOCZTAKE)`）。**カーネルが割り込んで描くと絵が壊れる。**
        //
        // 破壊テスト (ADR-0046, stderr-on-screen-test): 溜めずに、いままでどおり画面へ書く。
        // **`zi`の本文がカーソルの居る行ごと上書きされる形そのものである。**
        // **`screen-echo`が最下行を読んで検出する**（エラーがエコーエリアに
        // 出ていないことのほうが主張である）。
        #[cfg(not(feature = "stderr-on-screen-test"))]
        let deferred = errors && crate::console::push_pending_if_alternate(&kbuf[..read]);
        #[cfg(feature = "stderr-on-screen-test")]
        let deferred = {
            let _ = errors;
            false
        };
        if !deferred && crate::console::foreground_installed() {
            drop(bkl.take());
            crate::console::write_foreground_bytes(&kbuf[..read]);
            *bkl = Some(crate::bkl::acquire(crate::bkl::KernelEntry::Syscall));
        }
        // **先頭 [`WRITE_BUF_LEN`] バイトだけ控える。**
        let already = done as usize;
        if already < WRITE_BUF_LEN {
            let take = (WRITE_BUF_LEN - already).min(read);
            recorded[already..already + take].copy_from_slice(&kbuf[..take]);
        }
        done += read as u64;
    }

    // **1 回だけ引く（W1-c-3。`syscall_entry` の同じ箇所の注記）。**
    let state = state();
    state.write_fd.store(fd, Ordering::SeqCst);
    for (slot, value) in state.write_buf.iter().zip(recorded.iter()) {
        slot.store(*value, Ordering::SeqCst);
    }
    state
        .write_len
        .store(done.min(WRITE_BUF_LEN as u64), Ordering::SeqCst);
    done
}

/// `write(fd, buf, count)` のファイルの側（zi-c。ADR-0037）。
///
/// # RAM 複製への追記である
///
/// **fd は `O_WRONLY|O_TRUNC` で開かれており、open の時点で長さ 0 に切って
/// ある。** したがって**追記（`append_to_file`）が全置換の後半である。**
/// 位置（offset）は使わない——追記はイメージの中の `i_size` から続き、
/// **読みは `-EBADF` なので位置を読む者も居ない。**
///
/// # 検証の形はシリアルの側と同じである
///
/// **ページごとに検証し、検証済みトークン（`UserSlice`）から一時緩衝へコピーし、
/// そこから複製へ足す。** 踏み込む前に検証する契約は崩れない。
///
/// # シリアルへも画面へも出さない
///
/// ファイルへの write は端末への write ではない。**出力の多重化の判断
/// （`deferred-decisions.md`）にも触れない。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn sys_write_to_file(
    _fd: u64,
    buf: u64,
    count: u64,
    ino: u32,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> u64 {
    /// ページの大きさ。**検証の単位である。**
    const PAGE: u64 = 0x1000;

    // **配置のコピーを先に取る。** `Layout` は `Copy` で、`fs`（共有借用）は
    // この束で落ちる——`with_root_image_mut` の可変借用と重ならない
    // （`crate::vfs::with_root_image_mut` の doc の列挙）。
    let layout = match crate::vfs::root_filesystem() {
        Ok(fs) => fs.layout(),
        Err(e) => return (-errno_for_ext2(e)) as u64,
    };

    // 破壊テスト (zi-c, write-file-wrong-inode-test): 別の inode へ足す。
    // **戻り値もシリアルも正しく見える**——的のファイルだけが空のままになり、
    // syscall-test の読み戻し（58 番）が検出する。
    #[cfg(feature = "write-file-wrong-inode-test")]
    let ino = ino + 1;

    let mut done = 0u64;
    while done < count {
        let addr = match buf.checked_add(done) {
            Some(addr) => addr,
            None => return (-EFAULT) as u64,
        };
        // **一度に扱う量は 3 つの min である**（シリアルの側と同じ）。
        let to_page_end = PAGE - (addr & (PAGE - 1));
        let chunk = to_page_end.min(count - done).min(WRITE_BUF_LEN as u64);
        // **踏み込む前に検証する。**
        // SAFETY: 呼び出し元契約により page_table_root / direct_map は有効。
        let Some(slice) =
            (unsafe { validate_user_range(page_table_root, direct_map, addr, chunk) })
        else {
            // **届いた分だけを返す。** 届いていないものを届いたことにしない。
            return if done == 0 { (-EFAULT) as u64 } else { done };
        };
        let mut kbuf = [0u8; WRITE_BUF_LEN];
        // SAFETY: slice は検証済み。dst は chunk を収める。
        let read = unsafe { copy_from_user(&mut kbuf[..chunk as usize], &slice) };
        if read == 0 {
            return if done == 0 { (-EFAULT) as u64 } else { done };
        }

        // 破壊テスト (zi-c, write-file-skip-append-test): 複製へ足さない。
        // **検証も戻り値も正しい**——書いたつもりが複製に届いていない形で、
        // 戻り値では検出されない。syscall-test の読み戻し（58 番）が検出する。
        #[cfg(not(feature = "write-file-skip-append-test"))]
        {
            let appended = crate::vfs::with_root_image_mut(|image| {
                common::ext2::append_to_file(image, &layout, ino, &kbuf[..read])
            });
            match appended {
                Some(Ok(())) => {}
                // 空きが尽きた等。**届いた分だけを返す**（短い write）。
                Some(Err(_)) => {
                    return if done == 0 { (-EIO) as u64 } else { done };
                }
                // 複製前は書けない（open が拒んでいるので、来ない見込み）。
                None => return (-EROFS) as u64,
            }
        }

        done += read as u64;
    }
    done
}

/// NUL 終端のユーザー文字列を 1 本コピーする（S11-7）。
///
/// コピーしたバイト数（**NUL を含む**）を返す。**`dst` に収まらなければ `-E2BIG` である**
/// ——アドレスの誤りではなく量の問題なので、`-EFAULT` でも `-EINVAL` でもない。
///
/// # [`copy_user_path`] と同じ形である
///
/// **ページごとに検証してから読む。** 長さが先に分からないので、
/// **「今いるページの残り」を単位に検証しては読む。** 上限は `dst` の長さで、
/// **NUL が無い入力でも必ず止まる。**
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn copy_user_string(
    dst: &mut [u8],
    ptr: u64,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> Result<usize, i64> {
    /// ページの大きさ。**検証の単位である。**
    const PAGE: u64 = 0x1000;

    let mut copied = 0usize;
    while copied < dst.len() {
        let addr = ptr.checked_add(copied as u64).ok_or(EFAULT)?;
        let to_page_end = PAGE - (addr & (PAGE - 1));
        let chunk = to_page_end.min((dst.len() - copied) as u64);
        // SAFETY: 呼び出し元契約をそのまま渡す。
        let slice = unsafe { validate_user_range(page_table_root, direct_map, addr, chunk) }
            .ok_or(EFAULT)?;
        // SAFETY: slice は検証済み。dst の残りは chunk を収める。
        let read = unsafe { copy_from_user(&mut dst[copied..copied + chunk as usize], &slice) };
        if read == 0 {
            return Err(EFAULT);
        }
        for i in 0..read {
            if dst[copied + i] == 0 {
                return Ok(copied + i + 1);
            }
        }
        copied += read;
    }
    Err(E2BIG)
}

/// ユーザーの `argv` / `envp`（NULL 終端のポインタ配列）をコピーする（S11-7。f-2 で一般化）。
///
/// コピーしたバイト列を `dst` へ NUL 区切りで並べ、`(要素数, 使ったバイト数)` を返す。
///
/// # 線が当たる場所は 4 つある
///
/// **配列の終端が無い形**——NULL に当たるまで歩くので、**上限が要る。**
/// `max_count`（`argv` なら [`crate::userland::MAX_ARGV`]、`envp` なら
/// [`crate::userland::MAX_ENVP`]）を越えたら `-E2BIG` で止める。
/// **`common::ext2` の走査と同じ形で、進む量が正（8 バイト）で上限が有限である。**
///
/// **要素数の上限**——同上。**表と文字列が 1 ページに収まる根拠でもある。**
///
/// **1 本あたりの長さの上限**——[`copy_user_string`] が `dst` の残りで切る。
///
/// **全体の長さの上限**——`dst` の大きさ（`argv` なら [`MAX_ARGV_BYTES`]）。
/// **そして最後にページの判定がある**
/// （`build_initial_stack`）。**2 枚あるのは、緩衝の大きさとページの大きさが
/// 別の理由で決まっているからである。**
///
/// # 配列そのものが NULL なら `-EFAULT`
///
/// **配列を要求している。** 「引数が無い」は**空の配列**（先頭が NULL）で表す。
/// **`envp` も同じ規則である**（`ADR-0053` の Decision 2。**新しい規則を作らない**）。
///
/// # Safety
///
/// `page_table_root` / `direct_map` が [`validate_user_range`] の契約を満たすこと。
unsafe fn copy_user_string_array(
    dst: &mut [u8],
    base: u64,
    max_count: usize,
    page_table_root: PhysAddr,
    direct_map: DirectMap,
) -> Result<(usize, usize), i64> {
    /// 1 要素の大きさ（ポインタ）。
    const WORD: u64 = 8;

    if base == 0 {
        return Err(EFAULT);
    }

    let mut count = 0usize;
    let mut used = 0usize;
    loop {
        let slot = base.checked_add(count as u64 * WORD).ok_or(EFAULT)?;
        // SAFETY: 呼び出し元契約をそのまま渡す。
        let slice = unsafe { validate_user_range(page_table_root, direct_map, slot, WORD) }
            .ok_or(EFAULT)?;
        let mut word = [0u8; WORD as usize];
        // SAFETY: slice は検証済みで、word は 8 バイトを収める。
        let read = unsafe { copy_from_user(&mut word, &slice) };
        if read != WORD as usize {
            return Err(EFAULT);
        }
        let pointer = u64::from_le_bytes(word);
        if pointer == 0 {
            return Ok((count, used));
        }
        if count == max_count {
            // 破壊テスト (S11-7, spawn-e2big-as-einval): 量の問題を `-EINVAL` で返す。
            // **どちらも「引数が受け付けられない」なので、雑に見ると同じに見える。**
            // **Linux は分けている**——`execve` は長すぎる引数に `E2BIG` を返す。
            // **`syscall-test` の検算が食い違いを検出する。**
            #[cfg(not(feature = "spawn-e2big-as-einval"))]
            let errno = E2BIG;
            #[cfg(feature = "spawn-e2big-as-einval")]
            let errno = EINVAL;
            return Err(errno);
        }
        // SAFETY: 呼び出し元契約をそのまま渡す。
        let written = match unsafe {
            copy_user_string(&mut dst[used..], pointer, page_table_root, direct_map)
        } {
            Ok(written) => written,
            // 破壊テスト (S11-7, spawn-e2big-as-einval): こちらの経路も同じく潰す。
            // **要素数と長さは別の場所で落ちるので、両方を同じ形にする。**
            #[cfg(feature = "spawn-e2big-as-einval")]
            Err(E2BIG) => return Err(EINVAL),
            Err(errno) => return Err(errno),
        };
        used += written;
        count += 1;
    }
}

/// [`common::ext2::Ext2Error`] を errno へ変換する（S10-b）。
///
/// # 対応表はここに置く
///
/// **`common` は errno を知らない。** あちらは `no_std` の純粋ロジックで、
/// Linux の番号体系に依存しない（`common::elf` と同じ線である）。
/// **変換するのは、Linux の形で答える責任を持つ側である。**
///
/// # 全 20 種を明示する
///
/// **`_ =>` で捨てない。** 捨てると、新しい種類を足したときに黙って
/// `-EIO` のようなものへ落ちる。**列挙が増えたらここが落ちる**ようにしておく。
fn errno_for_ext2(error: common::ext2::Ext2Error) -> i64 {
    use common::ext2::Ext2Error as E;
    match error {
        // イメージそのものが読めない。**呼び出し側の引数の問題ではない。**
        E::TooShort
        | E::BadMagic
        | E::UnsupportedRevision(_)
        | E::BadBlockSizeShift(_)
        | E::BadInodeSize(_)
        | E::ZeroPerGroup
        | E::UnsupportedIncompatFeatures(_)
        | E::ImageTooSmall { .. }
        | E::BlockOutOfRange(_)
        | E::GroupDescriptorsOutOfRange
        | E::InodeOutOfRange(_)
        | E::InodeTableOutOfRange { .. }
        | E::FileBlockOutOfRange(_)
        | E::SparseBlock(_)
        | E::DirEntryTruncated { .. }
        | E::DirEntryMisaligned(_)
        | E::DirEntryRecordTooSmall { .. }
        | E::DirEntryRecordPastBlock { .. } => EIO,
        // 実装していない形。
        E::IndirectBlockUnsupported(_) => EIO,
        // ここから下は、呼び出し側の引数に対する答えである。
        E::NotADirectory(_) => ENOTDIR,
        E::NotFound => ENOENT,
        E::PathTooManyComponents(_) => ENAMETOOLONG,
    }
}

/// [`crate::userland::UserLoadError`] を errno へ変換する（S11-5）。
///
/// # 全 18 種を明示する
///
/// **`_ =>` で捨てない**（[`errno_for_ext2`] と同じ理由）。
///
/// # 大半は「カーネル側の不具合」である
///
/// **`Parse`・`Layout` が、渡されたイメージに対する答えである。**
/// **どちらも `-ENOEXEC` を返す**（2026-10-01。Linux の `execve` と同じ）——イメージがバイト列として壊れている
/// （`Parse`）ときも、セグメントの並びを受け付けられない（`Layout`）ときも、「実行できる形でない」である。
/// **`Parse` は、`ENOEXEC` を持つ前は `-EINVAL` を返していた。**
///
/// **`Read` は `-EIO` を返す**（2026-10-05）——イメージの中身ではなく、読むことそのものが失敗した。大きすぎて読めない
/// ファイル（ext2 の 2 段目の間接ブロック）も、ここへ来る。
fn errno_for_user_load(error: crate::userland::UserLoadError) -> i64 {
    use crate::userland::UserLoadError as E;
    match error {
        // 借りられない・入れる場所が無い。**時間を置けば変わりうる。**
        E::AllocatorUnavailable => EAGAIN,
        E::OutOfFrames => ENOMEM,
        // 渡されたものに対する答え。
        E::Parse(_) | E::Layout(_) | E::Placement(_) => ENOEXEC,
        E::Read(_) => EIO,
        E::ArgumentsTooLong => ENAMETOOLONG,
        // ここから下はカーネル側の事情である。
        E::AddressSpace(_)
        | E::NotCanonical(_)
        | E::Mapping { .. }
        | E::LeafFlags { .. }
        | E::DidNotExit
        | E::NoExitNoFold
        | E::ExitStatus(_)
        | E::DidNotFold
        | E::FoldMismatch
        | E::AbiMismatch
        | E::DestroyAccounting { .. }
        | E::WriteMismatch => EIO,
    }
}

/// [`crate::userland::SpawnError`] を errno へ変換する（S11-5）。
fn errno_for_spawn(error: crate::userland::SpawnError) -> i64 {
    use crate::userland::SpawnError as E;
    match error {
        E::TooDeep => EAGAIN,
        E::Lookup(e) => errno_for_ext2(e),
        // **イメージを読めなかった**（2026-10-05）。ファイルシステムが理由を持っていれば、その値にする。範囲の食い違いは
        // 入出力の誤りとして返す。
        E::Read(common::image_source::ImageReadError::Ext2(e)) => errno_for_ext2(e),
        E::Read(_) => EIO,
        E::IsDirectory => EISDIR,
        E::NotRegularFile => EACCES,
        E::TooLarge(_) => ENOMEM,
        E::ArgvMalformed => EINVAL,
        E::Load(e) => errno_for_user_load(e),
        E::DestroyAccounting { .. } => EIO,
    }
}

/// [`crate::vfs::FileTableError`] を errno へ変換する（S10-b）。
fn errno_for_file_table(error: crate::vfs::FileTableError) -> i64 {
    match error {
        crate::vfs::FileTableError::NoFreeDescriptor => EMFILE,
        crate::vfs::FileTableError::BadDescriptor(_) => EBADF,
    }
}

/// [`SYS_WRITE`] が最後に記録した fd。
pub fn last_write_fd() -> u64 {
    state().write_fd.load(Ordering::SeqCst)
}

/// [`SYS_WRITE`] が最後に記録したバイト数。
pub fn last_write_len() -> usize {
    state().write_len.load(Ordering::SeqCst) as usize
}

/// [`SYS_WRITE`] が最後に記録したバイト列を `dst` へコピーする。コピーした長さを返す。
pub fn last_write_bytes(dst: &mut [u8]) -> usize {
    let len = last_write_len().min(dst.len()).min(WRITE_BUF_LEN);
    for (slot, value) in dst.iter_mut().zip(state().write_buf.iter()).take(len) {
        *slot = value.load(Ordering::SeqCst);
    }
    len
}

/// 会計カウンタを 0 に戻す（往復検証の直前に呼ぶ）。
///
/// **終了の記録も戻す（S9-b-3-1）。** プロセスは順に 1 本ずつ走るので、
/// **前のプロセスの終了が次のプロセスのものとして読まれない**ようにする。
///
/// **`write` の記録も戻す（S9-b-3-2a）。** 戻していなかったので、
/// **`write` を発行しないプロセスについて「送っていない」を主張できなかった**
/// ——前のプロセスが送ったバイト列がそのまま残る。**1 本しか走らない間は
/// 差が出ないので、複数になって初めて要る**（`FAULT_CS` の戻し忘れと同じ形で、
/// `verification-coverage.md` に記録がある）。
pub fn reset_counters() {
    // **1 回だけ引く（W1-c-3。`syscall_entry` の同じ箇所の注記）。**
    let state = state();
    state.invocation_count.store(0, Ordering::SeqCst);
    state.unknown_numbers.store(0, Ordering::SeqCst);
    state.last_unknown_number.store(0, Ordering::SeqCst);
    state
        .signal_that_ended_the_process
        .store(0, Ordering::SeqCst);
    state.last_number.store(0, Ordering::SeqCst);
    for slot in state.last_args.iter() {
        slot.store(0, Ordering::SeqCst);
    }
    state.handler_sp.store(0, Ordering::SeqCst);
    state.in_ring3_at_entry.store(false, Ordering::SeqCst);
    state.process_exited.store(false, Ordering::SeqCst);
    state.process_end_setter.store(NO_THREAD, Ordering::SeqCst);
    state.process_exit_status.store(0, Ordering::SeqCst);
    state.futex_deadlock_address.store(0, Ordering::SeqCst);
    state.write_fd.store(0, Ordering::SeqCst);
    state.write_len.store(0, Ordering::SeqCst);
    for slot in state.write_buf.iter() {
        slot.store(0, Ordering::SeqCst);
    }
    // **probe の記録も戻す（S9-b-3-2a）。** 起動時の battery が発行した probe の
    // 引数が、ユーザープログラムのものとして読まれないようにする
    // （`verification-coverage.md` の「1 つしかない間は、リセット漏れが観測できない」）。
    PROBE_INVOKED.store(false, Ordering::SeqCst);
    for slot in PROBE_SEEN_ARGS.iter() {
        slot.store(0, Ordering::SeqCst);
    }
}

/// [`reset_counters`] が戻すもの、ひとそろい（S11-5）。
///
/// # なぜ「戻す」だけでなく「控える」が要るのか
///
/// **記録は 1 組しかない。** プロセスが順に 1 本ずつ走る間はそれで足りた——
/// **次の 1 本が始まる前に、前の 1 本の判定が済んでいる。**
///
/// **`spawn` が入れ子を作ると、そうではなくなる。** 子は親の途中で走り、
/// **[`reset_counters`] で親の記録を 0 にし、自分の `write` と `exit` を上書きする。**
/// **親の判定行は、子が送ったバイト列を親のものとして読む。**
///
/// **控えて戻す**（`crate::arch::x86_64::ring3::FoldRecord` と同じ形。あちらは例外による終了処理の記録である）。
///
/// # 大きさは 256 バイトに満たない
///
/// **スタックへ置く**（[`MAX_EXECUTABLE_SIZE`] とは扱いが違う）。
/// 内訳は `u64` が 10 個、`[u64; 6]` が 2 つ、`[u8; 64]` が 1 つ、`bool` が 3 つで、
/// **詰め物を含めても 232 バイトである。**
/// **`deferred-decisions.md` の「大きなスタック配列とガード幅」が示す 4096 バイトの
/// 前提を破らない。**
#[derive(Debug, Clone, Copy)]
pub struct Records {
    invocation_count: u64,
    unknown_numbers: u64,
    last_unknown_number: u64,
    last_number: u64,
    last_args: [u64; 6],
    handler_sp: u64,
    in_ring3_at_entry: bool,
    process_exited: bool,
    process_exit_status: u64,
    write_fd: u64,
    write_len: u64,
    write_buf: [u8; WRITE_BUF_LEN],
    probe_invoked: bool,
    probe_seen_args: [u64; 6],
}

/// 今の記録を控える（S11-5）。**[`reset_counters`] が戻す欄と 1 対 1 である。**
pub fn save_records() -> Records {
    // **1 回だけ引く（W1-c-3。`syscall_entry` の同じ箇所の注記）。**
    let state = state();
    let mut last_args = [0u64; 6];
    for (slot, value) in last_args.iter_mut().zip(state.last_args.iter()) {
        *slot = value.load(Ordering::SeqCst);
    }
    let mut write_buf = [0u8; WRITE_BUF_LEN];
    for (slot, value) in write_buf.iter_mut().zip(state.write_buf.iter()) {
        *slot = value.load(Ordering::SeqCst);
    }
    let mut probe_seen_args = [0u64; 6];
    for (slot, value) in probe_seen_args.iter_mut().zip(PROBE_SEEN_ARGS.iter()) {
        *slot = value.load(Ordering::SeqCst);
    }
    Records {
        invocation_count: state.invocation_count.load(Ordering::SeqCst),
        unknown_numbers: state.unknown_numbers.load(Ordering::SeqCst),
        last_unknown_number: state.last_unknown_number.load(Ordering::SeqCst),
        last_number: state.last_number.load(Ordering::SeqCst),
        last_args,
        handler_sp: state.handler_sp.load(Ordering::SeqCst),
        in_ring3_at_entry: state.in_ring3_at_entry.load(Ordering::SeqCst),
        process_exited: state.process_exited.load(Ordering::SeqCst),
        process_exit_status: state.process_exit_status.load(Ordering::SeqCst),
        write_fd: state.write_fd.load(Ordering::SeqCst),
        write_len: state.write_len.load(Ordering::SeqCst),
        write_buf,
        probe_invoked: PROBE_INVOKED.load(Ordering::SeqCst),
        probe_seen_args,
    }
}

/// 控えた記録を戻す（S11-5）。
pub fn restore_records(records: Records) {
    // **1 回だけ引く（W1-c-3。`syscall_entry` の同じ箇所の注記）。**
    let state = state();
    state
        .invocation_count
        .store(records.invocation_count, Ordering::SeqCst);
    state
        .unknown_numbers
        .store(records.unknown_numbers, Ordering::SeqCst);
    state
        .last_unknown_number
        .store(records.last_unknown_number, Ordering::SeqCst);
    state
        .last_number
        .store(records.last_number, Ordering::SeqCst);
    for (slot, value) in state.last_args.iter().zip(records.last_args.iter()) {
        slot.store(*value, Ordering::SeqCst);
    }
    state.handler_sp.store(records.handler_sp, Ordering::SeqCst);
    state
        .in_ring3_at_entry
        .store(records.in_ring3_at_entry, Ordering::SeqCst);
    state
        .process_exited
        .store(records.process_exited, Ordering::SeqCst);
    state
        .process_exit_status
        .store(records.process_exit_status, Ordering::SeqCst);
    state.write_fd.store(records.write_fd, Ordering::SeqCst);
    state.write_len.store(records.write_len, Ordering::SeqCst);
    for (slot, value) in state.write_buf.iter().zip(records.write_buf.iter()) {
        slot.store(*value, Ordering::SeqCst);
    }
    PROBE_INVOKED.store(records.probe_invoked, Ordering::SeqCst);
    for (slot, value) in PROBE_SEEN_ARGS.iter().zip(records.probe_seen_args.iter()) {
        slot.store(*value, Ordering::SeqCst);
    }
}

/// 今 Ring 3 が使っているウィンドウを返す（S9-b-3-2b）。
pub fn user_window() -> (u64, u64) {
    (
        state().user_window_start.load(Ordering::SeqCst),
        state().user_window_end.load(Ordering::SeqCst),
    )
}

/// ウィンドウを据え、**据える前の値を返す**（S9-b-3-2b）。
///
/// **戻すのは呼び出し側の責任である。** 現在の呼び出し元は
/// [`crate::arch::x86_64::run_excursion`] だけで、あちらが遠征の前後で対にしている。
/// **入れ子になる**（S11 の `spawn` から。**以前ここは「入れ子にならない」と書いていた**）。
/// **前の値を返す形にしてあるので、入れ子でも壊れない。** **W1-c-3 からウィンドウはスロットごとに持つので、
/// W1-c-4 で 2 本が同時に走っても据え合わない。**
pub fn set_user_window(start: u64, end: u64) -> (u64, u64) {
    let previous_start = state().user_window_start.swap(start, Ordering::SeqCst);
    let previous_end = state().user_window_end.swap(end, Ordering::SeqCst);
    (previous_start, previous_end)
}

/// [`PROBE_NUMBER`] が呼ばれたか（S9-b-3-2a）。
pub fn probe_invoked() -> bool {
    PROBE_INVOKED.load(Ordering::SeqCst)
}

/// [`PROBE_NUMBER`] の呼び出しで届いた 6 引数（S9-b-3-2a）。
pub fn probe_seen_args() -> [u64; 6] {
    core::array::from_fn(|i| PROBE_SEEN_ARGS[i].load(Ordering::SeqCst))
}

/// [`SYS_EXIT`] を受け取ったか（S9-b-3-1）。
/// `futex` の待つ場面の記録を消す（2026-10-06）。**載せる側が、判定の行に出した後に呼ぶ**——記録はスロットごとで、
/// 消さないと、親が終わるときに子のものをもう 1 度出す。
///
/// # 契約（境界の関数。2026-10-06）
///
/// - 記録を 0 に戻すだけである。
pub fn clear_futex_deadlock_address() {
    state().futex_deadlock_address.store(0, Ordering::SeqCst);
}

/// `futex` の `FUTEX_WAIT` で待つ場面になって、プロセスを終わらせたときのアドレス（2026-10-06。無ければ `None`）。
///
/// # 契約（境界の関数。2026-10-06）
///
/// - 読むだけで、何も変えない。載せる側が、プロセスが終わった後の判定の行に出す。
pub fn futex_deadlock_address() -> Option<u64> {
    match state().futex_deadlock_address.load(Ordering::SeqCst) {
        0 => None,
        address => Some(address),
    }
}

pub fn process_exited() -> bool {
    state().process_exited.load(Ordering::SeqCst)
}

/// [`SYS_EXIT`] が受け取った終了状態。[`process_exited`] が真のときだけ意味を持つ。
pub fn process_exit_status() -> u64 {
    state().process_exit_status.load(Ordering::SeqCst)
}

/// `syscall_entry` が呼ばれた回数。
pub fn invocation_count() -> u64 {
    state().invocation_count.load(Ordering::SeqCst)
}

/// 知らない番号（`-ENOSYS` を返した）の回数と、その最後の番号（2026-10-06。1 つも無ければ `(0, None)`）。
///
/// # 契約（境界の関数。2026-10-06）
///
/// - 読むだけで、何も変えない。載せる側が、プロセスが終わった後の行に出す。
pub fn unknown_numbers() -> (u64, Option<u64>) {
    let count = state().unknown_numbers.load(Ordering::SeqCst);
    let last = state().last_unknown_number.load(Ordering::SeqCst);
    (count, (count > 0).then_some(last))
}

/// `tkill` で自分へ送って、プロセスを終わらせることになったシグナルの番号（2026-10-06。無ければ `None`）。
///
/// # 契約（境界の関数。2026-10-06）
///
/// - 読むだけで、何も変えない。載せる側が、プロセスが終わった後の行に出す。
pub fn signal_that_ended_the_process() -> Option<u64> {
    match state().signal_that_ended_the_process.load(Ordering::SeqCst) {
        0 => None,
        signal => Some(signal),
    }
}

/// [`signal_that_ended_the_process`] の記録を消す（親が、子の記録をもう 1 度出さないため）。
pub fn clear_signal_that_ended_the_process() {
    state()
        .signal_that_ended_the_process
        .store(0, Ordering::SeqCst);
}

/// 直近に受け取った番号（RAX）。
pub fn last_number() -> u64 {
    state().last_number.load(Ordering::SeqCst)
}

/// 直近に受け取った 6 引数（RDI/RSI/RDX/R10/R8/R9 の順）。
pub fn last_args() -> [u64; 6] {
    core::array::from_fn(|i| state().last_args[i].load(Ordering::SeqCst))
}

/// `syscall_entry` が走ったときの RSP。RSP0 スタック範囲との照合に使う。
pub fn handler_sp() -> u64 {
    state().handler_sp.load(Ordering::SeqCst)
}

/// 入場時点で「今 Ring 3 にいる」が立っていたか（S8-b）。
pub fn in_ring3_at_entry() -> bool {
    state().in_ring3_at_entry.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// memfd の `read`・`write` の位置と長さの和が `off_t` に収まるか（2026-12-01）。**`i64::MAX` ちょうどまでは収まり、越えれば
    /// 収まらない。u64 であふれる形も収まらない。**
    #[test]
    fn a_memfd_range_must_end_within_off_t() {
        let top = i64::MAX as u64;
        assert!(super::memfd_range_fits(0, 8));
        assert!(super::memfd_range_fits(top - 4, 4));
        assert!(!super::memfd_range_fits(top - 4, 8));
        assert!(!super::memfd_range_fits(u64::MAX, 1));
        assert!(super::memfd_range_fits(16 * 1024 * 1024 - 1, 2));
    }

    /// `futex` の求めの分け方（`ADR-0081` の Addendum）——private の有無は見ず、全部 1 のビットの組だけを受け、期限つきと
    /// ほかの命令は `-ENOSYS` の側になる。
    #[test]
    fn futex_requests_are_sorted_into_wait_wake_and_unsupported() {
        const PRIVATE: u64 = 128;
        const CLOCK_REALTIME: u64 = 256;
        assert_eq!(classify_futex(FUTEX_WAIT, 0, 0), FutexRequest::Wait);
        assert_eq!(
            classify_futex(FUTEX_WAIT | PRIVATE, 0, 0),
            FutexRequest::Wait
        );
        assert_eq!(
            classify_futex(FUTEX_WAIT_BITSET | PRIVATE | CLOCK_REALTIME, 0, 0xffff_ffff),
            FutexRequest::Wait
        );
        assert_eq!(
            classify_futex(FUTEX_WAKE | PRIVATE, 0, 0),
            FutexRequest::Wake
        );
        assert_eq!(
            classify_futex(FUTEX_WAKE_BITSET, 0, 0xffff_ffff),
            FutexRequest::Wake
        );
        assert_eq!(
            classify_futex(FUTEX_WAIT, 0x7fff_0000, 0),
            FutexRequest::Unsupported
        );
        assert_eq!(
            classify_futex(FUTEX_WAIT_BITSET, 0, 1),
            FutexRequest::Unsupported
        );
        assert_eq!(
            classify_futex(FUTEX_WAKE_BITSET, 0, 1),
            FutexRequest::Unsupported
        );
        assert_eq!(classify_futex(3 | PRIVATE, 0, 0), FutexRequest::Unsupported); // FUTEX_REQUEUE
        assert_eq!(classify_futex(6, 0, 0), FutexRequest::Unsupported); // FUTEX_LOCK_PI
    }

    /// `clone` のフラグの分け方（M3a）——musl の組は `CLONE_DETACHED` と下位 8 ビットの有無に依らず受け、Linux が断る組は
    /// `-EINVAL` の側、`fork` の形は `-ENOSYS` の側になる。
    #[test]
    fn clone_flags_are_sorted_into_thread_invalid_and_unsupported() {
        assert_eq!(THREAD_CLONE_FLAGS, 0x3d0f00);
        assert_eq!(classify_clone_flags(0x7d0f00), CloneRequest::Thread);
        assert_eq!(classify_clone_flags(0x3d0f00), CloneRequest::Thread);
        assert_eq!(classify_clone_flags(0x7d0f00 | 17), CloneRequest::Thread);
        assert!(matches!(
            classify_clone_flags(0x7d0f00 & !CLONE_SIGHAND),
            CloneRequest::Invalid(_)
        ));
        assert!(matches!(
            classify_clone_flags(CLONE_SIGHAND | CLONE_THREAD),
            CloneRequest::Invalid(_)
        ));
        assert!(matches!(
            classify_clone_flags(0x7d0f00 | CLONE_NEWPID),
            CloneRequest::Invalid(_)
        ));
        assert!(matches!(
            classify_clone_flags(CLONE_NEWNS | CLONE_FS | 17),
            CloneRequest::Invalid(_)
        ));
        // `fork` と `vfork` の形、組の一部が欠けた形は、Linux では通るがここには無い。
        assert_eq!(classify_clone_flags(17), CloneRequest::Unsupported);
        assert_eq!(
            classify_clone_flags(CLONE_VM | 0x4000 | 17),
            CloneRequest::Unsupported
        );
        assert_eq!(
            classify_clone_flags(0x7d0f00 & !CLONE_SETTLS),
            CloneRequest::Unsupported
        );
        assert_eq!(
            classify_clone_flags(0x7d0f00 | 0x1000000),
            CloneRequest::Unsupported
        );
    }

    /// **`readv`・`writev` の範囲の確かめと、合計の切り詰め**（2026-10-09。Linux の `__import_iovec`）。
    #[test]
    fn iovecs_out_of_the_user_range_are_refused_and_the_total_is_clamped() {
        let limit = crate::arch::x86_64::USER_ADDRESS_LIMIT;
        // 収まる 2 本はそのまま。
        let mut ok = [(0x40_0000, 4), (0x40_1000, 8)];
        assert_eq!(check_iovecs(&mut ok), Ok(()));
        assert_eq!(ok, [(0x40_0000, 4), (0x40_1000, 8)]);
        // 先頭が正しく、2 本目が上限を越える（`SSIZE_MAX` の長さ）: `-EFAULT`。
        let mut far = [(0x40_0000, 4), (0x40_1000, i64::MAX as u64)];
        assert_eq!(check_iovecs(&mut far), Err(EFAULT));
        // 終わりが上限ちょうどは収まり、1 バイト越えると断る。長さ 0 でもアドレスは見る。
        assert_eq!(check_iovecs(&mut [(limit - 4, 4)]), Ok(()));
        assert_eq!(check_iovecs(&mut [(limit - 4, 5)]), Err(EFAULT));
        assert_eq!(check_iovecs(&mut [(limit + 1, 0)]), Err(EFAULT));
        // 合計が `MAX_RW_COUNT` を越える分は切り詰め、後ろの本は 0 にする（`-EINVAL` にはしない）。
        let big = 0x6000_0000;
        let mut clamped = [(0x1000_0000, big), (0x8000_0000, big), (0x1_0000_0000, 16)];
        assert_eq!(check_iovecs(&mut clamped), Ok(()));
        assert_eq!(clamped[0].1, big);
        assert_eq!(clamped[1].1, MAX_RW_COUNT - big);
        assert_eq!(clamped[2].1, 0);
    }

    /// **`mprotect` の中間テーブルの見積もりは、散らばったリーフでも、長い範囲でも足りる**（2026-10-08）。段ごとに、リーフの数と
    /// 範囲が触れる区切りの数の小さい方を数える。
    #[test]
    fn the_page_table_estimate_covers_scattered_leaves_and_long_ranges() {
        const MIB: u64 = 1 << 20;
        // 1 ページ: PT・PD・PDPT が 1 枚ずつまで。
        assert_eq!(page_tables_for(0x40_0000, 4096, 1), 3);
        // 64 MiB の中に散らばった 64 枚（別々の 2 MiB に 1 枚ずつ）: PT 32 枚（64 MiB が触れる 2 MiB の区切りの数）、PD・PDPT 1 枚ずつ。
        assert_eq!(page_tables_for(0x4000_0000, 64 * MIB, 64), 32 + 1 + 1);
        // 64 × 16 MiB（1 GiB）を 1 GiB の境をまたいで置き、全部の 262,144 枚をマップする形: PT 512 枚、PD 2 枚、PDPT 1 枚。
        assert_eq!(
            page_tables_for(0x4000_0000 + 0x20_0000, 1024 * MIB, 262_144),
            512 + 2 + 1
        );
        // 以前の見積もり（512 枚ごとに PT 1 枚と、両端で 6 枚）は、散らばった 64 枚で 6 枚しか見込まなかった。
        assert!(page_tables_for(0x4000_0000, 64 * MIB, 64) > 64 / 512 + 6);
        assert_eq!(page_tables_for(0x40_0000, 0, 0), 0);
    }

    /// **終了処理された子の値は、中断の目印（[`SPAWN_INTERRUPTED_FLAG`]）と重ならず、`0x1FFF` を越えない**
    /// （2026-09-27。運用者の決定）。**奇数のベクタと、ベクタ 16（#MF）・19（#XM）で確かめる**——**以前の
    /// `SYS_SPAWN` の形（`vector << 9`）では、奇数のベクタが目印のビットと重なり、16 と 19 は上限を越えた。**
    /// **終了は下位 8 ビットだけを返し、目印のビットを立てない。**
    #[test]
    fn a_spawn_status_never_meets_the_interrupted_mark_nor_passes_the_limit() {
        use crate::userland::SpawnOutcome;
        for exception in (0..32u64).chain([1, 3, 13, 16, 19]) {
            let status = spawn_status(&SpawnOutcome::Folded(exception));
            assert_eq!(
                status & SPAWN_INTERRUPTED_FLAG,
                0,
                "exception {exception}: {status:#x}"
            );
            assert!(status <= 0x1FFF, "exception {exception}: {status:#x}");
            assert_eq!(
                status & SPAWN_FOLDED_FLAG,
                SPAWN_FOLDED_FLAG,
                "exception {exception}"
            );
            assert_eq!(
                status & !SPAWN_FOLDED_FLAG,
                exception,
                "exception {exception}: {status:#x}"
            );
        }
        for exited in [0u64, 1, 0xFF, 0x100, 0x1FF, 0x2FF, u64::MAX] {
            let status = spawn_status(&SpawnOutcome::Exited(exited));
            assert_eq!(status, exited & 0xFF, "exit {exited:#x}");
            assert_eq!(status & (SPAWN_FOLDED_FLAG | SPAWN_INTERRUPTED_FLAG), 0);
        }
        assert_eq!(
            spawn_status(&SpawnOutcome::Interrupted),
            SPAWN_INTERRUPTED_FLAG
        );
    }

    /// **`Bgr` は「バイト 0 が青」——青 0・緑 8・赤 16。** `Rgb` では赤と青の位置が入れ替わる。
    /// **ピクセルは 32 ビットで、色は 8 ビットずつ。仮想の大きさは見える大きさと同じである。**
    #[test]
    fn the_color_offsets_follow_the_pixel_order() {
        assert_eq!(fb_color_offsets(true), (0, 8, 16));
        assert_eq!(fb_color_offsets(false), (16, 8, 0));
        let bgr = screen_var_info(1280, 800, true);
        assert_eq!(
            (bgr.xres, bgr.yres, bgr.xres_virtual, bgr.yres_virtual),
            (1280, 800, 1280, 800)
        );
        assert_eq!(bgr.bits_per_pixel, 32);
        assert_eq!(
            (bgr.red.offset, bgr.green.offset, bgr.blue.offset),
            (16, 8, 0)
        );
        assert_eq!(
            (bgr.red.length, bgr.green.length, bgr.blue.length),
            (8, 8, 8)
        );
        let rgb = screen_var_info(1280, 800, false);
        assert_eq!(
            (rgb.red.offset, rgb.green.offset, rgb.blue.offset),
            (0, 8, 16)
        );
    }

    /// **物理アドレス（`smem_start`）は 0 のままである。**
    #[test]
    fn the_screen_fix_info_does_not_give_out_the_physical_address() {
        let info = screen_fix_info(4_096_000, 5120);
        assert_eq!(&info.id[..9], b"zeikos-fb", "id");
        assert_eq!(&info.id[9..], &[0u8; 7], "the rest of id is 0");
        assert_eq!(info.smem_start, 0, "smem_start is not given out");
        assert_eq!((info.smem_len, info.line_length), (4_096_000, 5120));
        assert_eq!(
            (info.kind, info.visual),
            (FB_TYPE_PACKED_PIXELS, FB_VISUAL_TRUECOLOR)
        );
    }

    /// **実行できる形でないイメージは `-ENOEXEC`（8）で断る**（2026-10-01）——セグメントの並びを受け付けられないイメージも、
    /// バイト列として壊れているイメージも同じである。
    #[test]
    fn an_image_that_cannot_be_executed_is_reported_as_enoexec() {
        use crate::userland::UserLoadError;
        use common::elf::{ElfError, LayoutError};
        assert_eq!(ENOEXEC, 8);
        for layout in [
            LayoutError::EmptySegment { index: 0 },
            LayoutError::AddressOverflow { index: 0 },
            LayoutError::OutOfOrder { index: 1 },
            LayoutError::Overlap { index: 1 },
            LayoutError::MixedPermissionsInPage {
                index: 1,
                page: 0x400000,
            },
            LayoutError::FileDataInSharedPage {
                index: 1,
                page: 0x402000,
            },
            LayoutError::WritableAndExecutable { index: 0 },
        ] {
            assert_eq!(
                errno_for_user_load(UserLoadError::Layout(layout)),
                ENOEXEC,
                "{layout:?}"
            );
        }
        for broken in [
            UserLoadError::Parse(ElfError::BadMagic),
            UserLoadError::Parse(ElfError::SegmentAddressOverflow),
            UserLoadError::Parse(ElfError::SegmentFileRangeOutOfBounds),
        ] {
            assert_eq!(errno_for_user_load(broken), ENOEXEC, "{broken:?}");
        }
        // 読むことそのものの失敗は、イメージの形の答えではない。
        assert_eq!(
            errno_for_user_load(UserLoadError::Read(
                common::image_source::ImageReadError::Ext2(
                    common::ext2::Ext2Error::IndirectBlockUnsupported(0)
                )
            )),
            EIO
        );
    }

    /// `struct drm_clip_rect` は半開区間である。**空の矩形は断る。**
    #[test]
    fn a_clip_rect_is_half_open_and_refuses_empty_ones() {
        let rect = |x1, y1, x2, y2| DrmClipRect { x1, y1, x2, y2 };
        assert_eq!(
            clip_rect_area(&rect(200, 200, 360, 360)),
            Some((200, 200, 160, 160))
        );
        assert_eq!(clip_rect_area(&rect(0, 0, 1, 1)), Some((0, 0, 1, 1)));
        assert_eq!(clip_rect_area(&rect(10, 10, 10, 20)), None, "width 0");
        assert_eq!(clip_rect_area(&rect(10, 20, 20, 10)), None, "upside down");
    }
}
