#!/bin/sh
# Linux（WSL）の上で linux-programs/ のプログラムを走らせ、stdout と終了ステータスを参照として控える。
#
# ZeikOS の側は、同じプログラムを同じ引数で起こし、出た行と終了ステータスをこの参照と突き合わせる。
# 環境変数は空にする（`env -i`）。イメージの上では `syscall-test` が空の envp で起こす——数が参照に入るためである。
# 読むファイルは、イメージの seed（kernel/fsimage/seed/etc/motd）と同じ中身を Linux 側でも渡す。
#
# 使い方: tools/record-linux-reference.sh [プログラムの置き場]   （既定は target/linux-programs。先に build-linux-programs.sh）
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
bin=${1:-"$root/target/linux-programs"}
ref="$root/linux-programs/reference"
mkdir -p "$ref"

record() {
    name=$1
    if [ ! -x "$bin/$name" ]; then
        echo "skipped: $name (not built at $bin/$name)"
        return
    fi
    set +e
    env -i "$bin/$name" "$root/kernel/fsimage/seed/etc/motd" a b > "$ref/$name.txt"
    status=$?
    set -e
    printf 'exit status: %d\n' "$status" >> "$ref/$name.txt"
    echo "recorded: $ref/$name.txt (exit status $status)"
}
# 作業ディレクトリを / にして起こす（2026-11-02。ZeikOS の作業ディレクトリはいつも /。相対パスを確かめるイメージのため）。
record_from_root() {
    name=$1
    if [ ! -x "$bin/$name" ]; then
        echo "skipped: $name (not built at $bin/$name)"
        return
    fi
    set +e
    (cd / && env -i "$bin/$name" "$root/kernel/fsimage/seed/etc/motd" a b) > "$ref/$name.txt"
    status=$?
    set -e
    printf 'exit status: %d\n' "$status" >> "$ref/$name.txt"
    echo "recorded: $ref/$name.txt (exit status $status)"
}
record_with_open_stdin() {
    name=$1
    if [ ! -x "$bin/$name" ]; then
        echo "skipped: $name (not built at $bin/$name)"
        return
    fi
    set +e
    sleep 3 | env -i "$bin/$name" "$root/kernel/fsimage/seed/etc/motd" a b > "$ref/$name.txt"
    status=$?
    set -e
    printf 'exit status: %d\n' "$status" >> "$ref/$name.txt"
    echo "recorded: $ref/$name.txt (exit status $status)"
}

record_with_one_pipe() {
    name=$1
    if [ ! -x "$bin/$name" ]; then
        echo "skipped: $name (not built at $bin/$name)"
        return
    fi
    fifo=$(mktemp -u)
    mkfifo "$fifo"
    set +e
    env -i "$bin/$name" "$root/kernel/fsimage/seed/etc/motd" a b 0<>"$fifo" 1>"$fifo" 2> "$ref/$name.txt"
    status=$?
    set -e
    rm -f "$fifo"
    printf 'exit status: %d\n' "$status" >> "$ref/$name.txt"
    echo "recorded: $ref/$name.txt (exit status $status)"
}

# fd 0 を読むだけの読み端、fd 1 を書き端にして、3 つ目の引数を b と c に変えて 2 回起こす（ZeikOS の起動時の確かめと同じ形）。
# 読み端を読み書きで開くと、それも書き手に数えられて EOF が来ない。fd 3 で一時的に両側を持ってから exec で入れ替えるので、
# ほかのプロセスは端を持たない。行は標準エラーへ出すので、そちらを 2 回分続けて控える。
record_dup_ends() {
    name=$1
    if [ ! -x "$bin/$name" ]; then
        echo "skipped: $name (not built at $bin/$name)"
        return
    fi
    : > "$ref/$name.txt"
    for shape in b c; do
        fifo=$(mktemp -u)
        mkfifo "$fifo"
        set +e
        sh -c 'exec 3<>"$1" && exec env -i "$2" "$3" a "$4" 0<"$1" 1>"$1" 3<&-' sh "$fifo" "$bin/$name" \
            "$root/kernel/fsimage/seed/etc/motd" "$shape" 2>> "$ref/$name.txt"
        status=$?
        set -e
        rm -f "$fifo"
    done
    printf 'exit status: %d\n' "$status" >> "$ref/$name.txt"
    echo "recorded: $ref/$name.txt (exit status $status)"
}

record m1-rust
record m3a-rust
record m3a-mutex-rust
record m3a-fault-rust
record m3a-exit-group-rust
record m3a-exit-group-join-rust
record m3a-exit-group-waiters-rust
record m3a-exit-while-spinning-rust
record m3a-nested-clone-rust
record m3a-spawn-from-thread-rust
record m3a-exit-group-spin-rust
record m3a-exit-group-main-spins-rust
record m3a-exit-group-thread-spins-rust
record m3a-channel-tls-rust
record m3a-exit-with-waiting-thread-rust
record wl-socket-lock-rust
record wl-nonblock-rust
record wl-epoll-rust
# 主スレッドが標準入力を読んで眠るイメージ。書き手を開いたままのパイプを渡す（ZeikOS の起動時の確かめと同じ形）。
record_with_open_stdin wl-exit-group-waits-rust
record wl-memfd-seals-rust
# 壁の時計（2026-10-20）。値の行は標準エラーへ出すので、参照には入らない。
record wl-realtime-rust
# fd 0 と fd 1 に同じパイプの両端を渡すイメージ（ZeikOS の起動時の確かめと同じ形）。行は標準エラーへ出すので、そちらを控える。
record_with_one_pipe wl-fault-after-wait-rust
record_dup_ends wl-dup-ends-rust
# fd の上限（2026-10-22）。RLIMIT_NOFILE を ZeikOS の表の大きさまで下げてから埋める。
record wl-fd-limit-rust
# 受け付ける前の接続を残して閉じた listener の後に作った listener（2026-10-23）。
record wl-listener-reopen-rust
# パイプの readv・writev で眠る間に別のスレッドが writev する形（2026-10-23）。fd 0 と 1 に同じパイプを渡す。
record_with_one_pipe wl-iovec-threads-rust
# ppoll の待つ長さ・シグナルのマスク・確かめの順（2026-10-24）。
record wl-ppoll-rust
# memfd を伸ばす 2 回目の ftruncate（2026-10-26）。
record wl-memfd-grow-rust
# recvmsg が msghdr へ書き戻す欄（2026-10-26）。
record wl-recvmsg-name-rust
# 受け取られないまま閉じた接続の SCM_RIGHTS の fd（2026-10-27）。
record wl-close-queued-fd-rust
# 共有メモリのマッピングの数と munmap、マップしていない memfd を縮める ftruncate（2026-10-30）。
record wl-shm-mapping-refs-rust
# 相対パスと空のパスと getcwd（2026-11-02。作業ディレクトリを / にして採る）。
record_from_root wl-relative-path-rust
# pipe2 と、SCM_RIGHTS で運ぶパイプの端（2026-11-04）。RLIMIT_NOFILE を ZeikOS の表の大きさまで下げてから、満杯の表を見る。
record wl-pipe-rust
# パイプの書き端の read と、memfd の read・write・readv・writev・lseek（2026-11-30）。
record wl-memfd-io-rust
# zash の N 段のパイプと、コマンドの前の名前=値（2026-12-12）。--pipeline-test が zash で打つ行のうち、Linux と同じ答えになる
# ものを、同じ順に /bin/sh で走らせる。行は xtask の PIPELINE_TEST_LINES と同じにしておくこと（/bin/linux を置き場に読み替える）。
record_pipeline() {
    s="$bin/wl-stage-rust"
    if [ ! -x "$s" ]; then
        echo "skipped: zash-pipeline (not built at $s)"
        return
    fi
    (cd / && env -i /bin/sh -c "TAG=x $s a first | $s b | TAG=y $s c | $s d
TAG=z $s e first
echo tag.\$TAG.end
$s k first | $s l
$s p first | $s q | $s r | $s s") > "$ref/zash-pipeline.txt"
    echo "recorded: $ref/zash-pipeline.txt"
}
record_pipeline
record m1-c
record m3a-c
