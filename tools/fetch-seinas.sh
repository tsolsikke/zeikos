#!/bin/sh
# Seinas の release から、fbdev の裏側（seinas-fbdev。musl の静的 PIE）と、コンポジタ（seinas-standalone。2026-10-21）と、
# タスクバー（seinas-taskbar。2026-10-27）と、壁紙（seinas-wallpaper）と zeyes-min と同梱の壁紙（2026-11-05）と、それぞれの第三者の
# ライセンスのアーカイブを取る。
#
# - タグ・ファイル名・SHA-256 を固定する。SHA-256 が合わなければ、置かずに止まる（終了 1）。固定する SHA-256 は、その release の
#   SHA256SUMS の値である（版を上げるときは、SHA256SUMS を取ってコピーする）。
# - 取れた後は取り直さない（置き場に在って SHA-256 が合えば、何もせずに終わる）。CI はこの置き場をキャッシュする。
# - 置き場は target/linux-programs/（イメージへ入れるのは seinas-test の feature のビルドだけ。既定のイメージのバイトは変えない）。
#
# - ZEIKOS_SEINAS_SOURCE=<置き場> を与えると、ネットワークへは行かず、そこに在って SHA-256 が合うものだけをコピーする
#   （全検査が、作業ツリーへメインの置き場からコピーするのに使う。無ければコピーせずに終了 1。項目は今までどおり名指しで飛ぶ）。
#
# 使い方: tools/fetch-seinas.sh [置き場]   （既定は target/linux-programs）
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-"$root/target/linux-programs"}
mkdir -p "$out"

tag=v0.1.0

# **途中で終わったときは、作りかけの .part を残さない**（2026-12-21）。cp や curl が途中で失敗すると、set -e で終わる前に
# .part が残っていた。置いた後は tmp を空にするので、置いたファイルは消さない。
tmp=
trap 'if [ -n "$tmp" ]; then rm -f "$tmp"; fi' EXIT

# fetch <置き場の名前> <SHA-256> [release の上の名前] [タグ]（後の 2 つを省くと、置き場の名前と上の tag を使う）
fetch() {
    name=$1
    sha=$2
    remote=${3:-$name}
    from="https://github.com/tsolsikke/seinas/releases/download/${4:-$tag}"
    target="$out/$name"
    if [ -f "$target" ] && printf '%s  %s\n' "$sha" "$target" | sha256sum -c --status; then
        echo "kept: $target (SHA-256 matches; not fetched again)"
        return
    fi
    tmp="$target.part"
    if [ -n "${ZEIKOS_SEINAS_SOURCE:-}" ]; then
        src="$ZEIKOS_SEINAS_SOURCE/$name"
        if [ -f "$src" ] && printf '%s  %s\n' "$sha" "$src" | sha256sum -c --status; then
            # **cp と mv は別の行にする**（2026-12-21）。`&&` で繋ぐと、前の失敗では set -e が効かず、「copied:」と出して進んでいた。
            if ! cp "$src" "$tmp"; then
                echo "not copied: $name could not be copied from $src to $tmp (nothing placed)" >&2
                exit 1
            fi
            mv "$tmp" "$target"
            tmp=
            echo "copied: $target from $src (SHA-256 matches; not fetched)"
            return
        fi
        echo "not copied: $name is not at $ZEIKOS_SEINAS_SOURCE with the pinned SHA-256 (offline; not fetched either)" >&2
        return 1
    fi
    curl -fsSL --retry 3 -o "$tmp" "$from/$remote"
    if ! printf '%s  %s\n' "$sha" "$tmp" | sha256sum -c --status; then
        echo "refused: $remote from $from does not have the pinned SHA-256 $sha (not placed)" >&2
        exit 1
    fi
    mv "$tmp" "$target"
    tmp=
    echo "fetched: $target ($(wc -c < "$target") bytes, SHA-256 matches)"
}

fetch seinas-fbdev a27156872a714b5ec230abf9016f42468f9d1dba35ebef3eecae6cf7ad2f575b
chmod +x "$out/seinas-fbdev"
fetch seinas-fbdev-v0.1.0-third-party.tar.gz e527742e76f4a9b02910bf6cdaca6c6b3046102adca96d75edc917cf392945d6

# **Seinas のコンポジタ（seinas-standalone）・タスクバー（seinas-taskbar）・壁紙（seinas-wallpaper）・目玉のウィンドウ（zeyes-min）と、
# 同梱の壁紙。版を上げるときは、ここの値だけを差し替える**（2026-10-21 に v0.2.0 のコンポジタ。2026-10-27 に v0.3.0 へ上げ、タスクバーを
# 足した。2026-11-05 に v0.4.0 へ上げ、壁紙と zeyes-min と同梱の壁紙を足した。2026-11-30 に v0.4.1 へ、2026-12-20 に v0.4.2 へ上げた。どれも同じ release のものを組む）。置き場の名前には
# 版を入れない（kernel/build.rs と xtask は決まった名前を読む）。
seinas_tag=v0.4.2
fetch seinas-standalone 89c43250d9d6f3e3632e65969b7549b4c73b3c8d47bf14a7106168c3a9699bf8 seinas-standalone "$seinas_tag"
chmod +x "$out/seinas-standalone"
fetch seinas-standalone-third-party.tar.gz 55c828147c121edbbd13e3da7c2e082bac177db780df42fa4a64f0a6d9f8f065 "seinas-standalone-$seinas_tag-third-party.tar.gz" "$seinas_tag"
fetch seinas-taskbar 4f108f1e930a8af30b3d1cea66ff72fdf009c74191f54a736623716d0da66a2e seinas-taskbar "$seinas_tag"
chmod +x "$out/seinas-taskbar"
fetch seinas-taskbar-third-party.tar.gz ce3ac024be6171e499ebff5e4fe483eac02eba9a564e823cf58fd53827a6ff08 "seinas-taskbar-$seinas_tag-third-party.tar.gz" "$seinas_tag"
fetch seinas-wallpaper f0b18b51716f5c16c303a7115a39e7e6f3d9230a0b628866f4fdfa1873a4c022 seinas-wallpaper "$seinas_tag"
chmod +x "$out/seinas-wallpaper"
fetch seinas-wallpaper-third-party.tar.gz 44bc61e81f34e64063c3d300eb823299a680aedc2b7228f36603f3ec1a24e7f3 "seinas-wallpaper-$seinas_tag-third-party.tar.gz" "$seinas_tag"
fetch zeyes-min 90cd3b6968048d4d708a41200b10c5476a8c22111a71c27a08661a87fac72980 zeyes-min "$seinas_tag"
chmod +x "$out/zeyes-min"
fetch zeyes-min-third-party.tar.gz 3ff60c5ef48c1ebf892f68b17adb87f2ef948b19be60483e0549bfa98035ce22 "zeyes-min-$seinas_tag-third-party.tar.gz" "$seinas_tag"
fetch seinas-wallpapers.tar.gz a6768e7450117862e9b991a7a64f05b674c3853c17125bcca8bd42b7759bcd78 "seinas-wallpapers-$seinas_tag.tar.gz" "$seinas_tag"
