//! `waitchild`（2026-12-13。`ADR-0063` の Addendum）。**切り離しの子の待ち方と回収を確かめる。** `cargo xtask run --wait-child-test`
//! がシェルから打つ。
//!
//! # 形（最初の引数）
//!
//! - `twice`: `/bin/echo` を切り離しで起こし、`wait_child` を 2 回呼ぶ。2 回目は回収した後のハンドルなので `-ECHILD`（-10）である。
//! - `never`: スロット 3 の世代 0 のハンドル（3）を待つ。今の子ではないので `-ECHILD` である。
//! - `orphan`: `/bin/sleep 1` を切り離しで起こし、待たずに終わる。子は終わった後にカーネルが回収する。
//! - `hold`: `/bin/sleep 3` を切り離しで起こして待つ。待っている間に Ctrl+C を押すと、このプロセスが終わる。
//! - `other`: `waitchild keep` を切り離しで起こし、1 秒後に `/bin/echo` を 2 本起こす。2 本目は、ほかのプログラム（`keep`）の
//!   終わった子が枠を埋めているので `-EBUSY`（-16）である。
//! - `keep`: `/bin/echo` を切り離しで起こし、3 秒眠ってから待つ（`other` が起こす側）。
//! - `detached-orphan`: `waitchild orphan` を切り離しで起こして待つ。切り離しで走るプログラムが、子を待たずに終わる形である。
//!
//! どの形も、行を標準出力へ出して 0 で終わる。以前は `twice` と `never` が永久に待ち、`hold` は Ctrl+C の後も待ち続け、`orphan` の子は
//! 枠を埋めたまま残った（ZEIKOS-357・359）。

#![no_std]
#![no_main]

#[path = "userlib.rs"]
mod userlib;

use userlib::{exit, length_of, syscall3, wait_child, write_all, STDOUT};

/// `nanosleep`（Linux x86-64 の番号）。
const SYS_NANOSLEEP: u64 = 35;
/// 引数として読む上限。
const ARG_MAX: usize = 16;

fn number(value: i64) {
    let mut out = [0u8; 24];
    let mut at = out.len();
    let mut rest = value.unsigned_abs();
    loop {
        at -= 1;
        out[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if value < 0 {
        at -= 1;
        out[at] = b'-';
    }
    write_all(STDOUT, &out[at..]);
}

/// `waitchild: <text><value>` の 1 行。
fn line(text: &[u8], value: i64) {
    write_all(STDOUT, b"waitchild: ");
    write_all(STDOUT, text);
    number(value);
    write_all(STDOUT, b"\n");
}

/// `path` を、引数 1 つで切り離して起こす。ハンドルか `-errno`。
fn start(path: &[u8], arg: &[u8]) -> i64 {
    let argv = [path.as_ptr(), arg.as_ptr(), core::ptr::null()];
    let envp = [core::ptr::null()];
    // SAFETY: `path` と `arg` は NUL で終わる文字列で、`argv` と `envp` は NULL で終わる表である。
    unsafe { userlib::spawn_detached(path, &argv, &envp, 0) }
}

/// `seconds` 秒眠る。
fn sleep_seconds(seconds: i64) {
    let request = [seconds, 0i64];
    // SAFETY: `request` は `struct timespec`（16 バイト）の形の、読める領域である。
    unsafe { syscall3(SYS_NANOSLEEP, request.as_ptr() as u64, 0, 0) };
}

#[no_mangle]
pub unsafe extern "sysv64" fn zeikos_main(stack: *const u64) -> ! {
    // SAFETY: 呼び出し元契約により `stack` は初期スタックの先頭を指す。
    let mode: &[u8] = match unsafe { userlib::argument(stack, 1) } {
        // SAFETY: `argv` の文字列は NUL で終わる。
        Some(pointer) => unsafe {
            core::slice::from_raw_parts(pointer, length_of(pointer, ARG_MAX))
        },
        None => b"",
    };
    match mode {
        b"twice" => {
            let handle = start(b"/bin/echo\0", b"waitchild-echo\0");
            line(b"started /bin/echo as handle ", handle);
            line(b"the first wait returned ", wait_child(handle as u64));
            line(
                b"waiting again on the reaped handle returned ",
                wait_child(handle as u64),
            );
        }
        b"never" => {
            line(
                b"waiting on handle 3 (slot 3, generation 0) returned ",
                wait_child(3),
            );
        }
        b"orphan" => {
            let handle = start(b"/bin/sleep\0", b"1\0");
            line(b"started /bin/sleep 1 and ends without waiting for handle ", handle);
        }
        b"hold" => {
            let handle = start(b"/bin/sleep\0", b"3\0");
            line(b"waiting for /bin/sleep 3 with handle ", handle);
            line(b"the wait returned ", wait_child(handle as u64));
        }
        b"other" => {
            let keeper = start(b"/bin/waitchild\0", b"keep\0");
            line(b"started /bin/waitchild keep as handle ", keeper);
            sleep_seconds(1);
            let first = start(b"/bin/echo\0", b"waitchild-first\0");
            line(b"the first start returned handle ", first);
            line(
                b"the second start, while another program's ended child held a slot, returned ",
                start(b"/bin/echo\0", b"waitchild-second\0"),
            );
            if first >= 0 {
                wait_child(first as u64);
            }
            line(b"waiting for the keeper returned ", wait_child(keeper as u64));
        }
        b"detached-orphan" => {
            let maker = start(b"/bin/waitchild\0", b"orphan\0");
            line(
                b"the detached program that ended without waiting for its child ended: ",
                wait_child(maker as u64),
            );
        }
        b"keep" => {
            let handle = start(b"/bin/echo\0", b"waitchild-kept\0");
            sleep_seconds(3);
            line(b"the keeper waited for its ended child: ", wait_child(handle as u64));
        }
        _ => {
            write_all(
                STDOUT,
                b"waitchild: twice | never | orphan | hold | other | keep | detached-orphan\n",
            );
            exit(2)
        }
    }
    exit(0)
}
