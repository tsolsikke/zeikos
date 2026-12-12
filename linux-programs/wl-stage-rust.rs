//! `wl-stage-rust`: Linux 向けにビルドした、musl で静的リンクした Rust のプログラム（`std` を使う）。**シェルのパイプラインの 1 段**
//! として、受けた行に自分の名前を付けて次の段へ流す（2026-12-12。zash の N 段のパイプと「名前=値」の確かめ。`--pipeline-test`）。
//!
//! # 何をするか
//!
//! - 引数は `<名前> [first | slow]`。印は `<名前>` に、環境の `TAG` が在れば `[<TAG の値>]` を付けたもの（例: `a[x]`）。
//! - `first`: 最初の段として、`<印>: start` の 1 行を書いて終わる。
//! - `slow`: 2 秒待ってから、`first` と同じ 1 行を書く（次の段が起動できなかったときに、`-EPIPE` で戻ることを見るため）。
//! - どちらでもない: 標準入力を終わりまで読み、1 行ごとに `<印>: <行>` を書く。
//! - 書けなければ、`wl-stage-rust <名前>: write failed with errno <番号>` を標準エラーに出し、`EPIPE` なら 32、ほかは 1 で終わる。
//!   **Rust の標準ライブラリは `SIGPIPE` を無視する設定で始まる**ので、Linux でも `EPIPE` の errno で戻る。
//!
//! 4 段の `a first | b | c | d` は `d: c: b: a: start` を出す。前置きの `TAG=x` を付けた段だけが `[x]` を持つので、前置きがその段に
//! だけ効くことが行から読める。参照は `/bin/sh` で同じ行を走らせて採る（`linux-programs/reference/zash-pipeline.txt`）。
//!
//! # crate ではない
//!
//! `m1-rust` と同じで、`kernel/build.rs` が `rustc` を 1 回、`--target x86_64-unknown-linux-musl` で呼び、ディスクイメージの
//! `/bin/linux` に置く。起動時には起こさない（`--pipeline-test` がシェルから打つ）。

use std::io::{BufRead, Write};

const EPIPE: i32 = 32;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let name = args.get(1).cloned().unwrap_or_default();
    let mode = args.get(2).map(String::as_str).unwrap_or("");
    let tag = std::env::var("TAG")
        .map(|value| format!("[{value}]"))
        .unwrap_or_default();
    let label = format!("{name}{tag}");
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let written = match mode {
        "first" => writeln!(out, "{label}: start"),
        "slow" => {
            std::thread::sleep(std::time::Duration::from_secs(2));
            writeln!(out, "{label}: start")
        }
        _ => {
            let stdin = std::io::stdin();
            let mut result = Ok(());
            for line in stdin.lock().lines() {
                let Ok(line) = line else {
                    break;
                };
                result = writeln!(out, "{label}: {line}");
                if result.is_err() {
                    break;
                }
            }
            result
        }
    }
    .and_then(|()| out.flush());
    if let Err(error) = written {
        let errno = error.raw_os_error().unwrap_or(0);
        eprintln!("wl-stage-rust {name}: write failed with errno {errno}");
        std::process::exit(if errno == EPIPE { 32 } else { 1 });
    }
}
