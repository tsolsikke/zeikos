//! `wl-memfd-io-rust`: Linux 向けにビルドした、musl で静的リンクした Rust のプログラム（`std` を使う）。**パイプの書き端の
//! `read` と、memfd の `read`・`write`・`readv`・`writev`・`lseek`** を打ち、答えを 1 行ずつ出す（2026-11-30。`ADR-0065` の
//! Addendum。`docs/fd-kinds-and-syscalls.md` の「1回目の差」の read と write の欄）。
//!
//! # 何をするか
//!
//! 1. `pipe2` の書き端へ `read` と `readv` を打ち、errno を出す（Linux は `EBADF`）。
//! 2. 大きさ 0 の memfd へ `write` で 5 バイト書き、位置と大きさを出す（書けば伸びる）。先頭へ戻して `read` で読み、
//!    終わりで 0 が返ることを見る。
//! 3. 位置を大きさより先（10）へ置いて 1 バイト書き、大きさが 11 になり、間（5 から 9）が 0 で埋まることを見る。
//! 4. `writev`（2 つの iov）で終わりへ足し、`readv`（2 つの iov）で先頭から読み戻す。
//! 5. `ftruncate` で 4096 にして `mmap` し、`write` したバイトがマップから見え、マップへ書いたバイトが `read` で見えることを
//!    見る。
//! 6. 封を付けられる memfd に、`F_SEAL_GROW` を付けて終わりより先への `write` が `EPERM` で、中への `write` は通ることを見る。
//!    続けて `F_SEAL_WRITE` を付け、`write` が `EPERM` で断られることを見る。
//! 7. とても大きな位置（2026-12-01）。負の位置への `lseek` と、位置 `i64::MAX - 4` からの 8 バイトの `write`・`read` は、
//!    位置と長さの和が `off_t` を越えるので `EINVAL` である（標準出力。Linux と同じ）。16 MiB の前後への `write` と、
//!    16 MiB の memfd を 5 つ作る形は、ZeikOS の共有メモリの上限（1 つ 16 MiB・合わせて 64 MiB）に当たり、Linux とは
//!    答えが違うので、標準エラーに出す（参照とは突き合わせない。`ADR-0065` の 2026-11-30 の Addendum）。
//! 8. 縮めてから伸ばす（2026-12-15）。8 バイト書いた memfd を 3 バイトへ縮め、8 バイトへ伸ばすと、新しく見える 5 バイトは 0 である
//!    （Linux の `shmem_setattr` が、縮めるときにページの残りを 0 にする）。
//! 9. 書けない置き場からの `write`（2026-12-15）。全部が読めない置き場なら `EFAULT` で、大きさは変わらない。読める 4 バイトの後に
//!    読めないページが続く置き場から 8 バイト書くと、4 を返し、大きさは 4 だけ伸びる（Linux はコピーできた分だけ伸ばす）。
//! 10. ページをまたいで縮めてから伸ばす（2026-12-15）。2 ページと 100 バイトを書いて 100 バイトへ縮め、3 ページへ伸ばすと、
//!    100 バイトより後ろは全部 0 である（手放したページの先は、新しく取るページで、前の中身は見えない）。
//!
//! 終了ステータスは引数の数（4）。Linux でも同じ行を出す（`linux-programs/reference/wl-memfd-io-rust.txt`）。
//!
//! # 以前の Linux との差
//!
//! ZeikOS は、パイプの書き端と memfd の `read` を端末の道へ落として `EAGAIN` を返し、memfd の `write` を `EBADF` で断って
//! いた。2026-11-30 に直した。直す前の形では、パイプの書き端の `read` が `EBADF` でないので、名指しの行を出して 93 で終わる。
//!
//! # crate ではない
//!
//! `m1-rust` と同じで、`kernel/build.rs` が `rustc` を 1 回、`--target x86_64-unknown-linux-musl` で呼び、ディスクイメージの
//! `/bin/linux` に置く。**起動時に起こすのは `linux-socket-test` と `memfd-io-test` のビルドだけである。**

const NAME: &str = "wl-memfd-io-rust";

const EBADF: i32 = 9;
const SEEK_SET: i32 = 0;
const SEEK_CUR: i32 = 1;
const SEEK_END: i32 = 2;
const MFD_CLOEXEC: u32 = 1;
const MFD_ALLOW_SEALING: u32 = 2;
const F_ADD_SEALS: i32 = 1033;
const F_SEAL_GROW: i32 = 4;
const F_SEAL_WRITE: i32 = 8;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_SHARED: i32 = 1;
const MAP_PRIVATE: i32 = 2;
const MAP_ANONYMOUS: i32 = 0x20;
const PAGE: usize = 4096;

/// musl の `struct iovec`。
#[repr(C)]
struct IoVec {
    base: *mut u8,
    len: usize,
}

extern "C" {
    fn pipe2(fds: *mut i32, flags: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn read(fd: i32, buf: *mut u8, count: usize) -> isize;
    fn write(fd: i32, buf: *const u8, count: usize) -> isize;
    fn readv(fd: i32, iov: *const IoVec, count: i32) -> isize;
    fn writev(fd: i32, iov: *const IoVec, count: i32) -> isize;
    fn lseek(fd: i32, offset: i64, whence: i32) -> i64;
    fn ftruncate(fd: i32, length: i64) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn memfd_create(name: *const u8, flags: u32) -> i32;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
    fn __errno_location() -> *mut i32;
}

fn errno() -> i32 {
    // SAFETY: musl はスレッドごとの errno の置き場を返す。
    unsafe { *__errno_location() }
}

fn fail(what: &str, code: i32) -> ! {
    println!("{NAME}: {what}; exiting with {code}");
    std::process::exit(code)
}

/// 戻り値か、負の errno。
fn answer(ret: i64) -> i64 {
    if ret < 0 {
        -(errno() as i64)
    } else {
        ret
    }
}

fn read_into(fd: i32, buf: &mut [u8]) -> i64 {
    // SAFETY: `buf` はこの関数の中で生きている。
    answer(unsafe { read(fd, buf.as_mut_ptr(), buf.len()) } as i64)
}

fn write_from(fd: i32, buf: &[u8]) -> i64 {
    // SAFETY: `buf` はこの関数の中で生きている。
    answer(unsafe { write(fd, buf.as_ptr(), buf.len()) } as i64)
}

fn seek(fd: i32, offset: i64, whence: i32) -> i64 {
    // SAFETY: 整数だけを渡す。
    answer(unsafe { lseek(fd, offset, whence) })
}

/// 読めたバイトを、見える文字と `.`（0 のバイト）で出す形にする。
fn shown(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| if *byte == 0 { '.' } else { *byte as char })
        .collect()
}

fn new_memfd(name: &[u8], flags: u32) -> i32 {
    // SAFETY: NUL で終わる名前を渡す。
    let fd = unsafe { memfd_create(name.as_ptr(), flags) };
    if fd < 0 {
        fail(&format!("memfd_create failed with errno {}", errno()), 90);
    }
    fd
}

/// ZeikOS の共有メモリの上限（1 つ 16 MiB。`kernel/src/shm.rs` の `MAX_SHM_PAGES`）。Linux の memfd には無い。
const SHM_LIMIT: i64 = 16 * 1024 * 1024;

/// 位置 `at` へ `bytes` を書いた答え（`lseek` の答えと `write` の答え。`lseek` が断れば、書かずに 0）。
fn write_at(fd: i32, at: i64, bytes: &[u8]) -> (i64, i64) {
    let placed = seek(fd, at, SEEK_SET);
    if placed < 0 {
        return (placed, 0);
    }
    (placed, write_from(fd, bytes))
}

/// 縮めてから伸ばしたとき、新しく見える範囲が 0 であること（2026-12-15）。
fn shrink_then_grow() {
    let fd = new_memfd(b"memfd-io-shrink\0", MFD_CLOEXEC);
    write_from(fd, b"ABCDEFGH");
    // SAFETY: 整数だけを渡す。
    let shrunk = unsafe { ftruncate(fd, 3) };
    // SAFETY: 整数だけを渡す。
    let grown = unsafe { ftruncate(fd, 8) };
    seek(fd, 0, SEEK_SET);
    let mut whole = [0u8; 16];
    let got = read_into(fd, &mut whole);
    println!(
        "{NAME}: after writing ABCDEFGH, ftruncate to 3 answers {shrunk} and to 8 answers {grown}; the memfd reads as {}",
        shown(&whole[..got.max(0) as usize])
    );
    // SAFETY: 開いた memfd を閉じるだけである。
    unsafe { close(fd) };
}

/// ページをまたいで縮めてから伸ばしたとき、新しく見える範囲が全部 0 であること（2026-12-15）。
fn shrink_below_a_page_then_grow() {
    const KEPT: usize = 100;
    let fd = new_memfd(b"memfd-io-pages\0", MFD_CLOEXEC);
    let pattern: Vec<u8> = (0..2 * PAGE + KEPT).map(|at| b'a' + (at % 26) as u8).collect();
    let wrote = write_from(fd, &pattern);
    // SAFETY: 整数だけを渡す。
    let shrunk = unsafe { ftruncate(fd, KEPT as i64) };
    // SAFETY: 整数だけを渡す。
    let grown = unsafe { ftruncate(fd, (3 * PAGE) as i64) };
    seek(fd, 0, SEEK_SET);
    let mut whole = vec![0xffu8; 3 * PAGE];
    let mut got = 0usize;
    while got < whole.len() {
        let read = read_into(fd, &mut whole[got..]);
        if read <= 0 {
            break;
        }
        got += read as usize;
    }
    let kept = whole[..KEPT] == pattern[..KEPT];
    let not_zero = whole[KEPT..got].iter().filter(|&&byte| byte != 0).count();
    println!(
        "{NAME}: after writing {wrote} bytes, ftruncate to {KEPT} answers {shrunk} and to 3 pages answers {grown}; reading back gives {got} bytes, the first {KEPT} are kept = {kept}, and {not_zero} byte(s) after them are not 0"
    );
    // SAFETY: 開いた memfd を閉じるだけである。
    unsafe { close(fd) };
}

/// 書けない置き場からの `write` が、大きさを伸ばしたまま残さないこと（2026-12-15）。
fn writes_from_unreadable_places() {
    let fd = new_memfd(b"memfd-io-efault\0", MFD_CLOEXEC);
    write_from(fd, b"1234");
    // SAFETY: アドレス 8 は読めない置き場で、カーネルが確かめて `EFAULT` を返す（読み出しは起きない）。
    let refused = answer(unsafe { write(fd, 8 as *const u8, 4) } as i64);
    let size_after_refused = seek(fd, 0, SEEK_END);
    // 読める 1 ページの後に、読めないページを置く。
    // SAFETY: 2 ページの無名のマッピングを作るだけである。
    let pages = unsafe {
        mmap(
            std::ptr::null_mut(),
            2 * PAGE,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if pages as isize == -1 {
        fail(&format!("mmap of 2 anonymous pages failed with errno {}", errno()), 90);
    }
    // SAFETY: 上で作ったマッピングの 2 ページ目を外す。
    unsafe { munmap(pages.add(PAGE), PAGE) };
    // SAFETY: 1 ページ目の終わりの 4 バイトは、上で作ったマッピングの中である。
    unsafe { std::ptr::copy_nonoverlapping(b"wxyz".as_ptr(), pages.add(PAGE - 4), 4) };
    // SAFETY: 置き場の前半 4 バイトは読め、後半 4 バイトは外したページで、カーネルが確かめる。
    let partial = answer(unsafe { write(fd, pages.add(PAGE - 4), 8) } as i64);
    let size_after_partial = seek(fd, 0, SEEK_END);
    seek(fd, 0, SEEK_SET);
    let mut whole = [0u8; 16];
    let got = read_into(fd, &mut whole);
    println!(
        "{NAME}: a write of 4 bytes from an unreadable address answers {refused} and leaves the size at {size_after_refused}; a write of 8 bytes whose second half is unreadable answers {partial}, the size is {size_after_partial}, and the memfd reads as {}",
        shown(&whole[..got.max(0) as usize])
    );
    // SAFETY: 上で作ったマッピングの 1 ページ目を外す。
    unsafe { munmap(pages, PAGE) };
    // SAFETY: 開いた memfd を閉じるだけである。
    unsafe { close(fd) };
}

/// とても大きな位置への `write`（2026-12-01）。
fn large_writes() {
    let fd = new_memfd(b"memfd-io-large\0", MFD_CLOEXEC);
    // Linux と同じになるもの（標準出力。参照と突き合わせる）。
    let (placed, _) = write_at(fd, -5, b"12345678");
    let (at_top, wrote) = write_at(fd, i64::MAX - 4, b"12345678");
    let mut got = [0u8; 8];
    let read_top = read_into(fd, &mut got);
    println!(
        "{NAME}: lseek to -5 answers {placed}; at {at_top} (i64::MAX - 4), a write of 8 bytes answers {wrote} and a read of 8 bytes answers {read_top}; the size is {}",
        seek(fd, 0, SEEK_END)
    );
    // ZeikOS の 16 MiB の上限に当たるもの（標準エラー。Linux の memfd には上限が無いので、参照とは突き合わせない）。
    let (_, wrote) = write_at(fd, SHM_LIMIT, b"a");
    eprintln!("{NAME}: (not compared) at 16 MiB, a write of 1 byte answers {wrote}; the size is {}", seek(fd, 0, SEEK_END));
    let (_, wrote) = write_at(fd, SHM_LIMIT - 1, b"ab");
    eprintln!("{NAME}: (not compared) at 16 MiB - 1, a write of 2 bytes answers {wrote}; the size is {}", seek(fd, 0, SEEK_END));
    // SAFETY: 開いた memfd を閉じるだけである。
    unsafe { close(fd) };
    // 合わせて 64 MiB: 16 MiB の memfd を 4 つ作り、5 つ目を伸ばす。
    let mut held = Vec::new();
    for round in 0..5 {
        let fd = new_memfd(b"memfd-io-total\0", MFD_CLOEXEC);
        let (_, wrote) = write_at(fd, SHM_LIMIT - 1, b"z");
        eprintln!("{NAME}: (not compared) memfd {round} of 16 MiB: a write of 1 byte at 16 MiB - 1 answers {wrote}");
        held.push(fd);
    }
    for fd in held {
        // SAFETY: 開いた memfd を閉じるだけである。
        unsafe { close(fd) };
    }
}

fn main() {
    let argument_count = std::env::args().count();
    println!("{NAME}: main starts with {argument_count} argument(s)");

    // 1. パイプの書き端
    let mut ends = [0i32; 2];
    // SAFETY: 2 つの int の置き場を渡す。
    if unsafe { pipe2(ends.as_mut_ptr(), 0) } != 0 {
        fail(&format!("pipe2 failed with errno {}", errno()), 90);
    }
    let mut byte = [0u8; 8];
    let on_write_end = read_into(ends[1], &mut byte);
    let iov = IoVec { base: byte.as_mut_ptr(), len: byte.len() };
    // SAFETY: `iov` と `byte` はこの関数の中で生きている。
    let vectored = answer(unsafe { readv(ends[1], &iov, 1) } as i64);
    println!("{NAME}: read on the write end of a pipe answers {on_write_end}, and readv answers {vectored}");
    if on_write_end != -(EBADF as i64) {
        fail("read on the write end of a pipe did not fail with EBADF", 93);
    }
    // SAFETY: 開いた端を閉じるだけである。
    unsafe {
        close(ends[0]);
        close(ends[1]);
    }

    // 2. 書けば伸びる、先頭から読む
    let memfd = new_memfd(b"memfd-io\0", MFD_CLOEXEC);
    let wrote = write_from(memfd, b"hello");
    println!(
        "{NAME}: write of 5 bytes into an empty memfd answers {wrote}; the offset is {} and the size is {}",
        seek(memfd, 0, SEEK_CUR),
        seek(memfd, 0, SEEK_END)
    );
    let rewound = seek(memfd, 0, SEEK_SET);
    let mut got = [0u8; 8];
    let first = read_into(memfd, &mut got);
    let at_end = read_into(memfd, &mut got[..1]);
    println!(
        "{NAME}: after lseek to {rewound}, read of 8 bytes answers {first} ({}), and the next read answers {at_end}",
        shown(&got[..first.max(0) as usize])
    );

    // 3. 終わりより先へ書く
    let placed = seek(memfd, 10, SEEK_SET);
    let beyond = write_from(memfd, b"x");
    let size = seek(memfd, 0, SEEK_END);
    seek(memfd, 0, SEEK_SET);
    let mut whole = [0u8; 16];
    let whole_read = read_into(memfd, &mut whole);
    println!(
        "{NAME}: lseek to {placed} and a write of 1 byte answers {beyond}; the size is {size}, and the whole reads as {}",
        shown(&whole[..whole_read.max(0) as usize])
    );

    // 4. writev と readv
    seek(memfd, 0, SEEK_END);
    let mut left = *b"ab";
    let mut right = *b"cd";
    let out = [
        IoVec { base: left.as_mut_ptr(), len: 2 },
        IoVec { base: right.as_mut_ptr(), len: 2 },
    ];
    // SAFETY: 2 つの iov と、その先はこの関数の中で生きている。
    let wrote_vectored = answer(unsafe { writev(memfd, out.as_ptr(), 2) } as i64);
    seek(memfd, 0, SEEK_SET);
    let mut head = [0u8; 3];
    let mut tail = [0u8; 16];
    let into = [
        IoVec { base: head.as_mut_ptr(), len: head.len() },
        IoVec { base: tail.as_mut_ptr(), len: tail.len() },
    ];
    // SAFETY: 同上。
    let read_vectored = answer(unsafe { readv(memfd, into.as_ptr(), 2) } as i64);
    let tail_len = (read_vectored.max(0) as usize).saturating_sub(head.len());
    println!(
        "{NAME}: writev of 2 iovecs answers {wrote_vectored}; readv of 2 iovecs answers {read_vectored} ({}|{})",
        shown(&head),
        shown(&tail[..tail_len])
    );

    // 5. mmap と行き来する
    // SAFETY: 整数だけを渡す。
    let grown = unsafe { ftruncate(memfd, PAGE as i64) };
    // SAFETY: 1 ページを共有でマップする。
    let map = unsafe {
        mmap(
            std::ptr::null_mut(),
            PAGE,
            PROT_READ | PROT_WRITE,
            MAP_SHARED,
            memfd,
            0,
        )
    };
    if map as isize == -1 || grown != 0 {
        fail(&format!("ftruncate or mmap failed with errno {}", errno()), 90);
    }
    seek(memfd, 100, SEEK_SET);
    write_from(memfd, b"W");
    // SAFETY: 100 はマップした 1 ページの中である。
    let seen_in_map = unsafe { map.add(100).read_volatile() };
    // SAFETY: 200 はマップした 1 ページの中である。
    unsafe { map.add(200).write_volatile(b'M') };
    seek(memfd, 200, SEEK_SET);
    let mut from_map = [0u8; 1];
    read_into(memfd, &mut from_map);
    println!(
        "{NAME}: a byte written with write is seen in the mapping = {}, and a byte stored into the mapping is read back = {}",
        seen_in_map == b'W',
        from_map[0] == b'M'
    );
    // SAFETY: 上でマップした 1 ページを外す。
    unsafe { munmap(map, PAGE) };
    // SAFETY: 開いた memfd を閉じるだけである。
    unsafe { close(memfd) };

    // 6. 封
    let sealed = new_memfd(b"memfd-io-sealed\0", MFD_CLOEXEC | MFD_ALLOW_SEALING);
    write_from(sealed, b"1234");
    // SAFETY: 整数だけを渡す。
    let grow_sealed = unsafe { fcntl(sealed, F_ADD_SEALS, F_SEAL_GROW) };
    seek(sealed, 0, SEEK_SET);
    let inside = write_from(sealed, b"ab");
    seek(sealed, 0, SEEK_END);
    let past = write_from(sealed, b"z");
    println!(
        "{NAME}: with F_SEAL_GROW ({grow_sealed}), a write inside answers {inside} and a write past the end answers {past}"
    );
    // SAFETY: 整数だけを渡す。
    let write_sealed = unsafe { fcntl(sealed, F_ADD_SEALS, F_SEAL_WRITE) };
    seek(sealed, 0, SEEK_SET);
    let refused = write_from(sealed, b"q");
    seek(sealed, 0, SEEK_SET);
    let mut kept = [0u8; 8];
    let kept_len = read_into(sealed, &mut kept);
    println!(
        "{NAME}: with F_SEAL_WRITE ({write_sealed}), a write answers {refused}, and the memfd still reads as {}",
        shown(&kept[..kept_len.max(0) as usize])
    );
    // SAFETY: 開いた memfd を閉じるだけである。
    unsafe { close(sealed) };

    // 7. とても大きな位置への write（2026-12-01）
    large_writes();

    // 8. 縮めてから伸ばす（2026-12-15）
    shrink_then_grow();

    // 9. 書けない置き場からの write（2026-12-15）
    writes_from_unreadable_places();

    // 10. ページをまたいで縮めてから伸ばす（2026-12-15）
    shrink_below_a_page_then_grow();

    println!("{NAME}: done");
    std::process::exit(argument_count as i32);
}
