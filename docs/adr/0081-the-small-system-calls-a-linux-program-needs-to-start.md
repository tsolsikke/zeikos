# 0081. Linuxのプログラムが起動に要る小さなシステムコールと、シグナルの登録を受ける

## Status

Accepted（2026-10-06に運用者が設計案を承認し、同じ日に実装した）。

## Date

2026-10-06

## Context

- 目指す先は、muslで静的リンクしたLinuxのプログラムをそのまま動かすことである（`ADR-0074`）。2026-10-04の`strace`の実測（Rust・musl・静的PIEの`zeyes-min`）では、起動の最初に`arch_prctl`・`set_tid_address`・`rt_sigaction`（5回）・`sigaltstack`・`rt_sigprocmask`・`brk`・`mmap`・`mprotect`が並び、終わりは`exit_group`だった。glibcの側は`prlimit64`・`uname`・`readlink`も読む。
- このカーネルには、`arch_prctl`と`brk`以外が無かった。知らない番号は`-ENOSYS`で、libcは起動の途中で止まる。
- スレッドは1本しか無く、シグナルは1つも起きない（ユーザーの例外はプロセスの終了にする）。配送の仕組みを作る前に、登録だけを受けて起動を通す必要が在る。
- `mmap`・`mprotect`・`munmap`は別の課題である（この決定の範囲の外）。

## Decision

### 1. 小さなシステムコールを足す。振る舞いは、スレッドが1本・シグナルの配送が無い前提での、Linuxの形

| 呼び出し | 受ける形 |
|---|---|
| `set_tid_address` | アドレスを控えて、唯一のスレッドの番号（1）を返す。スレッドの終わりに0を書く仕組みは要らない |
| `rt_sigaction` | 下の2 |
| `rt_sigprocmask` | マスクを控え、前のマスクを返す。`SIGKILL`・`SIGSTOP`は塞げない。`sigsetsize`は8だけ |
| `sigaltstack` | 控えて、前の値を返す。`SS_DISABLE`、`MINSIGSTKSZ`未満（`-ENOMEM`）、知らないフラグ（`-EINVAL`）はLinuxと同じ |
| `exit_group` | `exit`と同じ分岐。スレッドが無い間は区別が無い |
| `futex` | `FUTEX_WAKE`は0。`FUTEX_WAIT`は値が違えば`-EAGAIN`。**値が同じ（待つ場面）なら、下の3** |
| `prlimit64` | 問い合わせだけ。`RLIMIT_STACK`は8MiB・無限、`RLIMIT_NOFILE`はfdの表の大きさ。変える求めは`-EPERM`、ほかの資源は`-EINVAL`、自分以外の`pid`は`-ESRCH` |
| `getrandom` | `AT_RANDOM`と同じ出所（`ADR-0080`）。暗号に使えない。1回に256バイトまで |
| `uname` | 下の4 |
| `readlink` | `/proc/self/exe`だけ、載せたときの名前を返す。ext2にシンボリックリンクは無いので、ほかは`-EINVAL`か`-ENOENT` |
| `fstat` | `stat`と同じ欄をfdから。開いたファイルはinodeの値、共有メモリは普通のファイル、ソケットとパイプはそれぞれの型、端末・入力・画面は文字装置 |
| `fcntl` | `F_GETFD`/`F_SETFD`/`F_GETFL`/`F_SETFL`は受けて0（`FD_CLOEXEC`も`O_NONBLOCK`も持たない——`exec`は無く、ソケットの読みはもとから待たない）。`F_DUPFD`/`F_DUPFD_CLOEXEC`は`arg`以上の最小の空き番号へコピーする。`F_ADD_SEALS`/`F_GET_SEALS`は共有メモリにだけ、受けて0 |
| `sendto` | `addr`が無ければ`write`と同じ。在れば`-EISCONN`。`flags`は見ない |

### 2. シグナルは、登録と問い合わせだけを受ける。配送はしない

- プロセスごとに64項の表（`sa_handler`・`sa_flags`・`sa_restorer`・`sa_mask`。カーネルが受ける`struct sigaction`の並び）を持ち、`rt_sigaction`で替えて、前の登録を返す。
- `SIGKILL`・`SIGSTOP`は替えられない（問い合わせはできる）。ハンドラ（`SIG_DFL`・`SIG_IGN`以外）の登録は、`SA_RESTORER`が無ければ`-EINVAL`——カーネルはハンドラから戻る道を自分では持たない（musl・glibcは必ず付ける）。
- **配送はしない。** どのシグナルも、まだ起きない。Rustの`std`が`SIGSEGV`・`SIGBUS`を代替スタックつきで登録するが、ユーザーのページフォルトは今までどおりプロセスの終了にする。`SIGPIPE`を`SIG_IGN`にする求めは控えるだけでよい——閉じた相手への`write`は、配送が無いので`-EPIPE`をそのまま返す。
- **表はプロセスの記録（`UserProcess`）に足さず、スロットと遠征の深さごとの静的な置き場に置く**（`kernel/src/process_state.rs`）。記録は載せる側の遠征スタックの上に在り、2KiBを足すと、子が走っている間ずっと残る枠が太る（`ADR-0079`）。`set_tid_address`のアドレスと、`readlink`が返す実行ファイルの名前も、同じ置き場に置く。

### 3. `FUTEX_WAIT`で待つ場面は、偽りの戻り値を返さず、名指ししてプロセスを終わらせる

- 値が同じなら、Linuxは誰かが起こすまで眠る。このカーネルには起こすスレッドが居ないので、眠れば永久に戻らない。
- **0や`-EINTR`を返して先へ進ませない**——行き詰まりを隠すと、ロックが壊れたまま走る。アドレスを控え、終了状態137（`128 + SIGKILL`。シェルが「シグナルで終わった」と見せる値）でプロセスを終わらせ、載せる側が`futex:`の行で名指しする。
- スレッド（M3a）が入ったら、本当に待つ形にする（`docs/deferred-decisions.md`）。
- **終わらせる呼び出しは、番号ではなく終了の印で見る。** `exit`だけを番号で見ていた入口の分岐を、「終了の印が立っていれば返らない」に変えた。`exit`・`exit_group`・`futex`の待つ場面が、同じ道を通る。

### 4. `uname`は、`sysname`を`Linux`、`release`を`6.1.0-zeikos`と答える

- Linuxと完全互換の方針（`ADR-0074`）である。libcは`sysname`と`release`を見て振る舞いを選ぶ——glibcは`release`の数字でカーネルの版を確かめ（`6.1`はglibc 2.3x以降が求める下限より上）、musl・Rustの`std`も`uname`の値を表示や判断に使う。
- `version`に`#1 ZeikOS`、`nodename`に`zeikos`、`machine`に`x86_64`、`domainname`に`(none)`を置く。この OS の名前は`version`で分かる。
- 欄は65バイト×6で、1欄ずつ書く（390バイトの控えを遠征スタックに置かない）。

## Alternatives Considered

1. **`FUTEX_WAIT`で0を返す**: 採らない。待つ場面を黙って通すと、ロックを取ったつもりで走る。
2. **`FUTEX_WAIT`で`-ENOSYS`を返す**: 採らない。musl・glibcは`futex`が無いことを想定せず、戻り値を見ずに進むことが在る。
3. **`uname`の`sysname`に`ZeikOS`と答える**: 採らない。libcが「知らないOS」として振る舞いを変えるか、止まる。方針（`ADR-0074`）に反する。
4. **シグナルの表を`UserProcess`に足す**: 採らない（上の2。遠征スタックの余りのため）。
5. **`fcntl`の`F_DUPFD`で、Linuxと同じにファイルの位置を共有する**: 今は採らない。`File`が位置を持つ作りで、共有するには位置を別の表へ出す必要が在る。`docs/deferred-decisions.md`に行を置いた。
6. **`sendto`の`flags`（`MSG_NOSIGNAL`・`MSG_DONTWAIT`）を見る**: 見ない。シグナルは無く、ソケットの書きは待たない。

## Consequences

- muslの静的なプログラムの起動の列（`arch_prctl`から`rt_sigprocmask`まで）が、`mmap`・`mprotect`を除いて通る。終わりの`exit_group`も通る。**→ `mmap`・`mprotect`は`ADR-0082`で入り、列の全部が通る**（2026-10-06）。
- `syscall-test`に検算を15本足した（80から94）。`FUTEX_WAIT`で待つ場面に入るプログラム（`/bin/futex-wait`）を`spawn`で起こし、137で終わることを見る。`syscall-test`自身も`exit_group`で終わる。
- 遠征スタックの使用量は変わっていない（実測。`syscall-test` 32,280のまま。小物の呼び出しは、載せる経路より浅い）。
- `.bss`が、プロセスごとの状態の表の分（4欄×約2.2KiB）増えた。
- 配送が無いので、`SIGSEGV`のハンドラを登録したプログラムも、ページフォルトで終わる（Linuxとの差。配送は別の課題）。

## Addendum（2026-10-06。M1の実測で足した小物）

Linux向けのmuslの静的なイメージ（`linux-programs/m1-rust`・`m1-c`。`ADR-0074`のM1）をLinux上で`strace`して、まだ無かったものと、Linuxと違っていたものを足した。決定1の表の続きである。

| 呼び出し | 受ける形 |
|---|---|
| `writev`・`readv` | `struct iovec`を1本ずつユーザーのアドレスから読み、`write`・`read`を1本ずつ呼ぶ（控えの配列を遠征スタックに置かない）。長さ0の本は飛ばす。途中で失敗したら、動いた分が在ればその数を、無ければ失敗を返す。`readv`は短く終わった本で止める。本の数は1,024（`UIO_MAXIOV`）まで |
| `poll`の`events`が0 | 開いているかの問い合わせ。開いていなければ`revents`に`POLLNVAL`、開いていれば何も起きない（Linuxと同じ。Rustの`std`が起動時に0・1・2へ打つ。**以前は`-EINVAL`で、`std`は`fcntl`へ落ちていた**）。負のfdは見ない |
| `lseek`の`SEEK_CUR`・`SEEK_END` | 今の位置・末尾からの符号つきの相対。負の位置は`-EINVAL`。末尾より先は、`File::seek_to`が末尾で止める（以前からの形） |
| `getpid`・`gettid` | 1（`set_tid_address`と同じ。プロセスもスレッドも1つずつ） |
| `madvise` | 助言は受けて何もしない（0）。ページの境界に無いアドレスは`-EINVAL` |
| `tkill` | 自分（1）以外は`-ESRCH`。シグナル0は問い合わせで0。登録が`SIG_IGN`のものと、既定が「無視」のもの（`SIGCHLD`・`SIGCONT`・`SIGURG`・`SIGWINCH`）は0で何も起きない。**それ以外は、配送が無いので、名指しの行を出してプロセスを終わらせる**（終了状態は`128 + sig`。muslの`abort`は`tkill(gettid(), SIGABRT)`なので134） |
| `clock_nanosleep`（2026-10-07。M2の実測で足した） | 相対の眠りと、`CLOCK_MONOTONIC`の絶対の時刻（`TIMER_ABSTIME`）を受け、`nanosleep`と眠りの本体を共にする。`CLOCK_REALTIME`の絶対は、壁の時計が無いので`-EINVAL`。`rem`は書かない（割り込まれて早く戻る道が無い）。**muslの`nanosleep`とRustの`std::thread::sleep`は、`nanosleep`ではなくこれを打つ**——無いと`-ENOSYS`で`std`が止まった（`ADR-0083`のAddendum） |

知らない番号（`-ENOSYS`を返した）の回数と最後の番号を数え、プロセスの終わりの行（`spawn: … ended`・`user-run: … left Ring 3`）に出すようにした。Linuxのプログラムが、知らない番号を1つも打たずに終わったことを、起動ログで見るためである。数えはスロットの記録で、`spawn`の前後で親のものを退避して戻す（ほかの記録と同じ）。

実測（2026-10-06）: `m1-rust`はLinuxでもZeikOSでも39回のシステムコールで、同じ出力と終了ステータス4。`m1-c`はLinuxで16回、ZeikOSで21回——ZeikOSではfd 1が端末なので`ioctl(TIOCGWINSZ)`が通り、muslのstdoutが行ごとの緩衝になって`writev`が増える（Linuxでも端末に出せば同じ）。

## Addendum（2026-10-08。`uname`の方針と`/etc/os-release`）

決定4（`uname`は`sysname`に`Linux`を返す）について、運用者の決定（2026-10-07）を、文言を変えずに記録する。

> ZeikOSは独自カーネルであり、Linuxカーネルを使用しない。既存のLinuxユーザーランドとの互換性のため、unameのsysnameにはLinuxを返す。製品名と独自のバージョンはos-release等で示す。この応答自体は、Linuxの全機能への対応を保証しない。

`uname`は、libcやプログラムが振る舞いを選ぶための答えなので、Linuxと同じ形を返す（決定4はそのままである）。製品としての名前とバージョンを示す役は、`/etc/os-release`に分ける。Linuxの上のディストリビューションと同じ分け方なので、os-releaseを読む既存のプログラムが、そのまま製品名を読める。

決めたこと（運用者の決定。2026-10-08）。

- **バージョンは`VERSION_ID="0.1"`、`VERSION="0.1 (Cycle 1)"`とする。** Cycleごとに0.1ずつ上げる。1.0は節目のために取っておく。
- **`ID_LIKE`は置かない。** `ID_LIKE`は「このディストリビューションに近い」という意味で、ツールはそれを見て、そのディストリビューションのパッケージやパスの決まりを当てにする。ZeikOSには、パッケージの互換がある既存のディストリビューションが無い。
- **今は`/etc/os-release`だけを置く。** freedesktop.orgの推奨は、本体を`/usr/lib/os-release`に置き、`/etc/os-release`をそこへのシンボリックリンクにする形である。ext2のシンボリックリンクにはまだ対応していないので、対応したらその形に移す（`docs/deferred-decisions.md`に行を置いた）。
- **`HOME_URL`は公開リポジトリとする。**

ファイルの中身は次のとおりである。フィールドの書き方はfreedesktop.orgのos-releaseの仕様に沿う。ディスクイメージのシード（`kernel/fsimage/seed/etc/os-release`）に置き、パーミッションはほかのシードのファイルと同じ0644である。

```
NAME="ZeikOS"
ID=zeikos
VERSION_ID="0.1"
VERSION="0.1 (Cycle 1)"
PRETTY_NAME="ZeikOS 0.1 (Cycle 1)"
HOME_URL="https://github.com/tsolsikke/zeikos"
DOCUMENTATION_URL="https://github.com/tsolsikke/zeikos/tree/main/docs"
```

**置いたフィールドと、置かなかったフィールド**（2026-10-08。運用者の決定）。置いたのは、上の`NAME`・`ID`・`VERSION_ID`・`VERSION`・`PRETTY_NAME`・`HOME_URL`と、文書の入口の`DOCUMENTATION_URL`である。`BUILD_ID`は置かない——コミットのハッシュなどを入れると、コミットごとにディスクイメージのバイトが変わり、イメージの再現性（キャッシュがあってもなくても同じバイトになること）を壊す。`BUG_REPORT_URL`は、外から報告を受ける先を決めてから置く（課題はJiraで管理していて、GitHubのIssuesは使っていない）。`ANSI_COLOR`・`VERSION_CODENAME`・`SUPPORT_URL`・`LOGO`は、それを読んで使う側（色を付けて名前を出すシェル、Cycleの名前、サポートの窓口、デスクトップ）ができてから置く。

**製品名を表示するときは、`/etc/os-release`から読む。** シェルや将来のデスクトップが製品名やバージョンを出すときは、`PRETTY_NAME`（無ければ`NAME`と`VERSION`）を読む。`uname`の`sysname`（`Linux`）を製品名として出さない。製品名とバージョンの置き場を1つにして、Cycleで上げるときに直す場所を1か所にするためである。

採らなかった案。

1. **`uname`の`release`や`version`に製品のバージョンを入れて、そこを製品名の置き場にする**: 採らない。`release`はlibcがカーネルのバージョンとして読むので、製品のバージョンで動かすとlibcの振る舞いが変わる。
2. **`ID_LIKE=debian`などを置く**: 採らない（上の理由。パッケージの互換が無いのに、あるように読まれる）。

## Addendum（2026-10-14。futexの最小——本当に待つ形。スレッド（M3a）のために前倒しした）

決定3は、起こすスレッドが居ない間の形だった。スレッドの池（`ADR-0085`）が入ったので、`FUTEX_WAIT`で本当に待つ形にした（`kernel/src/syscall.rs`の`sys_futex`）。

- **受けるもの。** `FUTEX_WAIT`と、ビットの組が全部1の`FUTEX_WAIT_BITSET`（muslの`__timedwait`は絶対時刻の期限のためにこれを打ち、ビットの組は必ず全部1である）、`FUTEX_WAKE`と、ビットの組が全部1の`FUTEX_WAKE_BITSET`。**`FUTEX_PRIVATE_FLAG`と`FUTEX_CLOCK_REALTIME`は見ない**（`ADR-0085`の決定4。futexはプロセスの中だけなので、privateでないものも同じ扱い。`docs/deferred-decisions.md`）。アドレスは4バイト境界でなければ`-EINVAL`。
- **待ちのキーは、プロセス（Ring 3のスロット）とユーザーのアドレスの組である**（`crate::task::Wait::Futex`）。待つ理由は今までどおり`Task`の欄（`WaitSet`）に置き、欄の外に待つ者の一覧を持たない。**キーのスロットはプロセスの代わりである**——入れ子の`spawn`の子は同じスロットで走るが、スレッドを持つプロセスは`spawn`しない（`clone`の3段目の断り）ので、キーはぶつからない。入れ子とスレッドが同居する段では、キーに深さを足す。`FUTEX_WAKE`は同じキーで待つタスクを多くても`val`本起こし、起こした本数を返す（相手が居なければ0）。
- **値を確かめてから眠るまでは、BKLの内側（IF=0）である。** `FUTEX_WAKE`もBKLの内側で欄を見るので、「値を見てから`Waiting`にする」までに起こしが入ることは無い（`sys_read`と同じ形）。待っている間はBKLを持たない。起こされたら0を返し、呼ぶ側が値を見直す（空振りの起こしは、`ADR-0061`でもfutexの仕様でも許される）。
- **行き詰まりの検出は残す。** 眠ると誰も起こせないとき——同じプロセスに、ほかに`Ready`のタスクも、futex以外の理由（パイプ・ソケット・キーボード・タイマ。プロセスの外が起こせる）で待つタスクも居ないとき——は、眠らずに今までどおりアドレスを控えて137で終わらせる（`crate::task::another_task_of_the_slot_could_wake`。純粋な関数で、単体試験が固定する）。**スレッドが1本だけのプロセスは、必ずこれに当たる**ので、この段では起動ログの振る舞いが変わらない（アドレスを伏せた突き合わせで差が0）。**本当に眠る道は、この段では一度も通らない**——通すのは`clone`の3段目の確かめ（`docs/verification-coverage.md`）。`futex_deadlock_address`の欄は、`ADR-0085`の対応表で「消す」としていたが、この検出のために残す。
- **対象外のもの（来たら`-ENOSYS`）と、来たときの扱い。**
  - 期限つきの待ち（`timeout`が0でない`FUTEX_WAIT`は相対の時刻、`FUTEX_WAIT_BITSET`は絶対の時刻）——`pthread_cond_timedwait`・`sem_timedwait`・Rustの`park_timeout`が打つ。来たら、`WaitSet`に`Wait::Timer`を一緒に入れる形で待つ（`poll`の集合と同じ作り。締切はタイマが起こす）。
  - `FUTEX_REQUEUE`・`FUTEX_CMP_REQUEUE`——muslの`pthread_cond_broadcast`が、待ち手をmutexへ付け替えるために打つ。来たら、キーを付け替える形（1本起こし、残りの`Wait::Futex`のアドレスを書き換える）で足す。
  - PI（`FUTEX_LOCK_PI`など）とrobust（`set_robust_list`は受けて控えるだけ）——muslは使わない。使う利用者が出るまで足さない。
  - 全部1でないビットの組——使う利用者が出るまで足さない。

## 参照（2026-10-15）

シグナル（M3b）は、セルフホスティングの各段の設計で確かめる条件の1つである（`ADR-0086`）。

## Addendum（2026-10-22。`getrandom`の`flags`の確かめをLinuxの順にそろえる）

Seinasのコンポジタは、識別子を作るときに、Rustの`rand`を通して`getrandom`を`flags` 0で呼ぶ（長さ0の問い合わせと、32バイト）。**「ZeikOSは`GRND_INSECURE`の形だけを受ける」という報告は、受ける`flags`の話としては当たっていない**——`flags` 0は前から受けていた（`syscall-test`の86番）。当たっているのは、返す値の質が`GRND_INSECURE`相当だという点である。

- **どの`flags`でも待たない。** Linuxの`flags` 0と`GRND_RANDOM`は、CRNGが種を得る（`crng_ready`）まで待ち、それから暗号に使える値を返す。ZeikOSの出所はエントロピーをためる所を持たず、`RDRAND`かTSCからその場で値を作るので、待たずに出せる。**言えるのは「待たずに出せる」ことだけで、`crng_ready`が約束する暗号の強さは無い**（`docs/deferred-decisions.md`の「`AT_RANDOM`の16バイトが、暗号に使える乱数ではない」の行）。今の利用者（Seinasの識別子）に要るのは、待たずに値が出ることである。暗号に使える乱数（`RDRAND`を持つCPUだけを準備ができたとする形や、CRNGと種の集め方を作る形）は、別の課題の候補にする。
- **確かめの順をLinux（v6.18の`drivers/char/random.c`）にそろえた。** `flags`は`unsigned int`として読み（上の32ビットは見ない）、知らないビットは`-EINVAL`、`GRND_INSECURE | GRND_RANDOM`も`-EINVAL`、準備を待つ段は無く、書き先を確かめてから書く。長さ0は0を返す。以前は、`GRND_INSECURE | GRND_RANDOM`を受け、上の32ビットのどれかが立っていれば`-EINVAL`を返していた。
- **Linuxとの差（直さない）。** 書き先の途中から書けないとき、Linuxは書けたバイト数を返し（後ろ16バイトがマップされていない32バイトで16）、ZeikOSは先に全体を確かめて`-EFAULT`を返す。`syscall-test`は、この形で`-EFAULT`を確かめ、差を控える1行を出す。1回に256バイトまでしか書かない件（上のDecision）は、今回は触らない。
- **確かめ。** `syscall-test`の129番が、`flags` 0・`GRND_NONBLOCK`・`GRND_RANDOM`・`GRND_INSECURE`・`GRND_NONBLOCK|GRND_INSECURE`・上の32ビットだけを立てた値で16を、`GRND_INSECURE|GRND_RANDOM`と知らないビット（0x8）で`-EINVAL`を、NULLと長さ0で0を、後ろ半分がマップされていない32バイトで`-EFAULT`を見る。期待の値は、同じ組み合わせをWSL（6.18）のLinuxで生の`syscall`として打って取った（最後の形だけはLinuxが16を返す）。

## Addendum（2026-11-06。`prctl`は`PR_SET_NAME`だけを受ける）

Seinasのコンポジタは、クライアントが切れると片付けのスレッドを名前つきで作る。Rustのstdが`prctl(PR_SET_NAME)`（157）を打ち、失敗は無視する。番号を知らなかったので、カーネルが「知らない番号」の行を出していた。

- **`PR_SET_NAME`は受けて0を返す。名前は持たない。** 名前を読むのは`/proc`と`PR_GET_NAME`だけで、どちらも無い。
- **ほかのオプションは、`prctl-refused:`の行を出して`-EINVAL`を返す。**
- **Linuxとの差。** 名前のアドレスを読まないので、読めないアドレスでも0を返す（Linuxは`-EFAULT`）。持ち越しの表に行がある。
- **確かめ。** `--seinas-zeyes-exit-test`の`no_unknown_number`。


## Addendum（2026-12-13。`readv`は、何か読めた後の置き場では待たない）

バグ探し（C2S3）で、4バイト入ったパイプへの`readv`（4バイトと100バイトの置き場）が、1本目を満たした後に2本目の`read`で眠ることが分かった。Linuxはすぐ4を返す。Linuxのパイプ・ソケット・端末は、`iovec`の全部を1回の読みとして扱い、何か読めたら待たずに返す（`fs/pipe.c`の`pipe_read`）。muslのstdioは`readv`で読むので、パイプを`fgets`で読むプログラムが、次のデータかEOFまで止まりうる。

- **2本目より後の置き場は、待たない読みにする。** 1本ずつ`read`を呼ぶ形（上のDecisionの表）は変えない。何か読めた後の`read`は、待つ種類のfd（パイプ・eventfd・timerfd・ソケット・入力・端末）でも待たず、読めるものが無ければ`-EAGAIN`で止まり、それまでに読めた数を返す。
- **Linuxとの差（直さない）。** 端末は、1本目が1行をちょうど満たしたとき、Linuxは次の行を読まないが、ZeikOSは打たれていれば2本目に読む。eventfdを`EFD_SEMAPHORE`で8バイトより大きく読むと、Linuxは8を返すが、ZeikOSは1本ごとに読む。どちらも、今の利用者には当たらない。
- **確かめ。** `wl-pipe-rust`の`readv`の行（`cargo xtask run --linux-socket-test`）。別のスレッドが少し後に4バイト書くので、2本目で待つ形なら8を返し、Linuxの参照と合わなくなる。直す前のカーネルで8になることを確かめた。
