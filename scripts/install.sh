#!/bin/sh
# hdir 설치 스크립트 (macOS, Linux). 저장소를 clone한 폴더에서 실행합니다.
# (hdir installer for macOS/Linux; run it from a clone of the repository.)
#
#   sh scripts/install.sh            # 단계마다 물어봅니다
#   sh scripts/install.sh --yes      # 모든 질문에 기본값으로 답합니다
#
# 단계: 1) cargo install  2) 아이콘 글꼴(D2Coding Nerd Font)  3) 터미널 글꼴 안내
#       4) icons 설정(config.toml)  5) 셸 rc 파일에 셸 통합(h 명령) 추가
#
# 옵션
#   -y, --yes              모든 질문에 기본값으로 답함
#   --skip-build           cargo install 건너뜀
#   --no-font              글꼴 설치 건너뜀
#   --no-terminal-font     터미널 글꼴 안내 건너뜀
#   --no-shell             셸 rc 수정 건너뜀
#   --icons-nerd           글꼴이 준비되면 묻지 않고 config.toml에 icons = "nerd" 기록
#   --font-archive PATH    내려받는 대신 쓸 로컬 글꼴 아카이브 (.zip, 그 밖에는 tar로 풂)
#   -h, --help
#
# 테스트 전용 환경 변수 (for tests only; the real pinned hashes are never weakened by default):
#   HDIR_INSTALL_TEST_SHA256     기대 해시를 이 값으로 바꿈 (가짜 아카이브 검증용)
#   HDIR_INSTALL_TEST_NO_SYSTEM  1이면 fc-cache를 실행하지 않고, --skip-build(또는 TEST_CARGO)를 요구함
#   HDIR_INSTALL_TEST_CARGO      NO_SYSTEM과 함께일 때 cargo 대신 실행할 가짜 cargo 경로
#   HDIR_INSTALL_SOURCE_ONLY     1이면 함수만 읽고 실행하지 않음

FONT_VERSION=v3.5.1
FONT_BASE_URL="https://github.com/ryanoasis/nerd-fonts/releases/download/$FONT_VERSION"
FONT_SHA256_TARXZ=acdc66f5df6e64a7e1d41f89930b163da5345cf45f7dd08e41a98da255002c95
FONT_SHA256_ZIP=8d1597b1537afdc8f2f7c75036a8224bc837e6c248062b80013a13258258541d
FONT_FILES="D2KodingLigatureNerdFontMono-Regular.ttf D2KodingLigatureNerdFontMono-Bold.ttf"
FONT_FAMILY='D2KodingLigature Nerd Font Mono'

YES=0
SKIP_BUILD=0
NO_FONT=0
NO_TERMINAL_FONT=0
NO_SHELL=0
ICONS_NERD=0
FONT_ARCHIVE=
FAILED=0
TMP_FONT_DIR=
TMP_CONFIG=
STAMP=$(date +%Y%m%d%H%M%S)

say() { printf '%s\n' "$*"; }

# 임시 파일·폴더 정리 (EXIT, INT, TERM에서 호출)
cleanup_tmp() {
  if [ -n "$TMP_FONT_DIR" ]; then rm -rf -- "$TMP_FONT_DIR"; fi
  if [ -n "$TMP_CONFIG" ]; then rm -f -- "$TMP_CONFIG"; fi
}

# 질문. --yes면 기본값, 입력이 터미널이 아니면 안전한 기본값(아니오).
# ask "질문" y|n
ask() {
  if [ "$YES" = 1 ]; then
    if [ "$2" = y ]; then say "$1 -> 예 (--yes)"; return 0; fi
    say "$1 -> 아니오 (--yes)"
    return 1
  fi
  if [ ! -t 0 ]; then
    say "$1 -> 건너뜀 (대화형 입력이 아님; 기본값을 쓰려면 --yes)"
    return 1
  fi
  if [ "$2" = y ]; then hint='[Y/n]'; else hint='[y/N]'; fi
  printf '%s %s ' "$1" "$hint"
  read -r ans || return 1
  case $ans in
    '') [ "$2" = y ] ;;
    y | Y | yes | YES | Yes | 예 | 네) return 0 ;;
    *) return 1 ;;
  esac
}

backup_file() {
  cp -p -- "$1" "$1.hdir-backup-$STAMP" && say "  백업: $1.hdir-backup-$STAMP"
}

# ---- 1. hdir 설치 ----------------------------------------------------------

repo_root() {
  dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd) || return 1
  dirname -- "$dir"
}

# 테스트 전용: HDIR_INSTALL_TEST_NO_SYSTEM=1일 때만 HDIR_INSTALL_TEST_CARGO(가짜 cargo 경로)를 쓴다
cargo_cmd() {
  if [ "${HDIR_INSTALL_TEST_NO_SYSTEM:-}" = 1 ] && [ -n "${HDIR_INSTALL_TEST_CARGO:-}" ]; then
    printf '%s\n' "$HDIR_INSTALL_TEST_CARGO"
  else
    printf '%s\n' cargo
  fi
}

install_hdir() {
  ih_cargo=$(cargo_cmd)
  if ! command -v "$ih_cargo" >/dev/null 2>&1; then
    say 'cargo를 찾을 수 없습니다. Rust를 먼저 설치하세요: https://rustup.rs'
    exit 1
  fi
  root=$(repo_root) || exit 1
  say "hdir 설치: cargo install --path $root --locked"
  if ! "$ih_cargo" install --path "$root" --locked; then
    say 'cargo install이 실패했습니다.'
    exit 1
  fi
}

# ---- 2. 아이콘 글꼴 --------------------------------------------------------

font_dir() {
  if [ "$(uname -s)" = Darwin ]; then
    printf '%s\n' "$HOME/Library/Fonts"
  else
    printf '%s\n' "${XDG_DATA_HOME:-$HOME/.local/share}/fonts"
  fi
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -- "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 -- "$1" | awk '{print $1}'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 -r -- "$1" | awk '{print $1}'
  else
    return 1
  fi
}

# expected_sha256 zip|tar
expected_sha256() {
  # 테스트 전용 환경 변수는 로컬 아카이브(--font-archive)와 함께일 때만 따른다
  if [ -n "${HDIR_INSTALL_TEST_SHA256:-}" ]; then
    if [ -n "$FONT_ARCHIVE" ]; then
      say '경고: HDIR_INSTALL_TEST_SHA256 때문에 기대 해시를 바꿨습니다 (테스트 전용).' >&2
      printf '%s\n' "$HDIR_INSTALL_TEST_SHA256"
      return 0
    fi
    say '경고: HDIR_INSTALL_TEST_SHA256은 --font-archive와 함께일 때만 쓰므로 무시합니다.' >&2
  fi
  if [ "$1" = zip ]; then
    printf '%s\n' "$FONT_SHA256_ZIP"
  else
    printf '%s\n' "$FONT_SHA256_TARXZ"
  fi
}

file_size() { wc -c <"$1" | tr -d ' '; }

download() {
  if command -v curl >/dev/null 2>&1; then
    curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL -o "$2" -- "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$2" -- "$1"
  else
    say 'curl 또는 wget이 필요합니다.'
    return 1
  fi
}

# font_work TMPDIR: 성공하면 0 (설치됨 또는 이미 있음)
font_work() {
  fw_tmp=$1
  if [ -n "$FONT_ARCHIVE" ]; then
    fw_archive=$FONT_ARCHIVE
    case $fw_archive in *.zip) fw_kind=zip ;; *) fw_kind=tar ;; esac
    if [ ! -f "$fw_archive" ]; then
      say "글꼴 아카이브가 없습니다: $fw_archive"
      return 1
    fi
  else
    if command -v xz >/dev/null 2>&1; then
      fw_kind=tar
      fw_name=D2Coding.tar.xz
    elif command -v unzip >/dev/null 2>&1; then
      fw_kind=zip
      fw_name=D2Coding.zip
    else
      say '글꼴을 풀려면 xz(tar.xz) 또는 unzip(zip)이 필요합니다. 하나를 설치한 뒤 다시 실행하세요.'
      return 1
    fi
    fw_archive=$fw_tmp/$fw_name
    say "글꼴 내려받는 중: $FONT_BASE_URL/$fw_name"
    download "$FONT_BASE_URL/$fw_name" "$fw_archive" || { say '내려받기에 실패했습니다.'; return 1; }
  fi
  fw_want=$(expected_sha256 "$fw_kind")
  fw_have=$(sha256_of "$fw_archive") || { say 'sha256sum, shasum, openssl 중 하나가 필요합니다.'; return 1; }
  if [ "$fw_have" != "$fw_want" ]; then
    say '글꼴 아카이브의 SHA-256이 고정된 값과 다릅니다. 아무것도 설치하지 않습니다.'
    return 1
  fi
  fw_x=$fw_tmp/x
  mkdir -p -- "$fw_x" || return 1
  if [ "$fw_kind" = zip ]; then
    command -v unzip >/dev/null 2>&1 || { say 'zip을 풀려면 unzip이 필요합니다.'; return 1; }
    unzip -q -o -- "$fw_archive" -d "$fw_x" || { say '압축을 풀지 못했습니다.'; return 1; }
  else
    tar -xf "$fw_archive" -C "$fw_x" || { say '압축을 풀지 못했습니다. (tar.xz는 xz가 필요합니다)'; return 1; }
  fi
  fw_dir=$(font_dir)
  fw_todo=
  for fw_f in $FONT_FILES; do
    fw_src=$(find "$fw_x" -type f -name "$fw_f" | head -n 1)
    if [ -z "$fw_src" ]; then
      say "아카이브에 $fw_f 이(가) 없습니다. 아무것도 설치하지 않습니다."
      return 1
    fi
    if [ -f "$fw_dir/$fw_f" ] && [ "$(file_size "$fw_dir/$fw_f")" = "$(file_size "$fw_src")" ]; then
      continue
    fi
    fw_todo="$fw_todo $fw_f"
  done
  if [ -z "$fw_todo" ]; then
    say "글꼴이 이미 설치되어 있습니다 (already installed): $fw_dir"
    return 0
  fi
  mkdir -p -- "$fw_dir" || return 1
  for fw_f in $fw_todo; do
    fw_src=$(find "$fw_x" -type f -name "$fw_f" | head -n 1)
    cp -- "$fw_src" "$fw_dir/$fw_f" && chmod 644 "$fw_dir/$fw_f" || return 1
    say "  설치: $fw_dir/$fw_f"
  done
  if [ "$(uname -s)" != Darwin ] && [ "${HDIR_INSTALL_TEST_NO_SYSTEM:-}" != 1 ] && command -v fc-cache >/dev/null 2>&1; then
    fc-cache -f "$fw_dir" >/dev/null 2>&1
  fi
  say "글꼴 설치 완료. 글꼴 이름: $FONT_FAMILY"
  return 0
}

# 글꼴을 쓸 수 있는 상태(설치됨 또는 이미 있음)면 0
install_font() {
  if_tmp=$(mktemp -d "${TMPDIR:-/tmp}/hdir-font.XXXXXX") || return 1
  TMP_FONT_DIR=$if_tmp
  font_work "$if_tmp"
  if_rc=$?
  rm -rf -- "$if_tmp"
  TMP_FONT_DIR=
  if [ "$if_rc" != 0 ]; then FAILED=1; fi
  return "$if_rc"
}

# ---- 3. 터미널 글꼴 안내 ---------------------------------------------------

terminal_font_help() {
  say "[3] 터미널 글꼴을 '$FONT_FAMILY'로 바꾸세요 (터미널 설정은 직접 고치지 않습니다):"
  say '  Terminal.app: 설정 > 프로파일 > 텍스트 > 서체 > 변경'
  say '  iTerm2: Settings > Profiles > Text > Font'
  say '  GNOME Terminal: 설정 > 프로파일 > 텍스트 > 사용자 정의 글꼴'
  say '  그 밖의 터미널: 설정에서 글꼴을 고르세요.'
}

# ---- 4. icons 설정 ---------------------------------------------------------

config_path() { printf '%s\n' "${XDG_CONFIG_HOME:-$HOME/.config}/hdir/config.toml"; }

# resolve_link PATH: 심볼릭 링크를 끝까지 따라간 경로 (링크가 아니면 그대로)
resolve_link() {
  rl_path=$1
  rl_n=0
  while [ -L "$rl_path" ] && [ "$rl_n" -lt 20 ]; do
    rl_t=$(readlink "$rl_path") || return 1
    case $rl_t in
      /*) rl_path=$rl_t ;;
      *) rl_path=$(dirname -- "$rl_path")/$rl_t ;;
    esac
    rl_n=$((rl_n + 1))
  done
  printf '%s\n' "$rl_path"
}

# config.toml 최상위에 icons = "nerd"를 넣음. 기존 내용은 그대로, 중복 없음.
set_icons_nerd() {
  si_cfg=$(resolve_link "$1") || return 1
  si_line='icons = "nerd"'
  if [ ! -f "$si_cfg" ]; then
    mkdir -p -- "$(dirname -- "$si_cfg")" || return 1
    printf '%s\n' "$si_line" >"$si_cfg" || return 1
    say "  $si_cfg 를 만들고 $si_line 을 넣었습니다."
    return 0
  fi
  si_n=$(awk '/^[[:space:]]*\[/ {exit} /^[[:space:]]*icons[[:space:]]*=/ {print NR; exit}' "$si_cfg") || return 1
  if [ -n "$si_n" ]; then
    si_cur=$(sed -n "${si_n}p" "$si_cfg")
    if printf '%s\n' "$si_cur" | grep -Eq '^[[:space:]]*icons[[:space:]]*=[[:space:]]*"nerd"[[:space:]]*(#.*)?$'; then
      say '  config.toml에 이미 icons = "nerd"가 있습니다.'
      return 0
    fi
    if ! ask "config.toml에 이미 '$si_cur'가 있습니다. $si_line 으로 바꿀까요?" n; then
      say "  바꾸지 않았습니다. 직접 $si_line 으로 고치세요."
      return 0
    fi
  fi
  # 같은 폴더의 임시 파일에 쓰고 mv로 바꾼다: 원본을 자르지 않는다. cp -p로 권한을 그대로 가져온다.
  TMP_CONFIG=$(mktemp "$(dirname -- "$si_cfg")/.hdir-config.XXXXXX") || { say '  config.toml 폴더에 쓸 수 없습니다.'; return 1; }
  if ! cp -p -- "$si_cfg" "$TMP_CONFIG"; then say '  임시 파일을 만들지 못했습니다.'; return 1; fi
  if [ -n "$si_n" ]; then
    awk -v n="$si_n" -v line="$si_line" 'NR == n {print line; next} {print}' "$si_cfg" >"$TMP_CONFIG"
  else
    awk -v line="$si_line" '!d && /^[[:space:]]*\[/ {print line; print ""; d = 1} {print} END {if (!d) print line}' "$si_cfg" >"$TMP_CONFIG"
  fi || { say '  config.toml을 만들지 못했습니다. 원본은 그대로입니다.'; return 1; }
  backup_file "$si_cfg" || { say '  백업에 실패했습니다. 원본은 그대로입니다.'; return 1; }
  if ! mv -f -- "$TMP_CONFIG" "$si_cfg"; then say '  config.toml을 바꾸지 못했습니다. 원본은 그대로입니다.'; return 1; fi
  TMP_CONFIG=
  say "  $si_cfg 에 $si_line 을 넣었습니다."
}

# ---- 5. 셸 통합 ------------------------------------------------------------

# quote_sh PATH: bash/zsh용 작은따옴표 인용
quote_sh() {
  printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"
}

# quote_fish PATH: fish용 (\\ 와 \' 만 이스케이프)
quote_fish() {
  printf "'%s'" "$(printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e "s/'/\\\\'/g")"
}

# rc_for SHELL: 셸 이름 -> rc 파일 (모르면 실패)
rc_for() {
  case $1 in
    bash)
      # macOS 터미널은 로그인 셸이라 .bash_profile을 읽는다
      # 로그인 bash는 .bash_profile, .bash_login, .profile 중 처음 있는 것만 읽으므로,
      # 이미 있는 것을 가리지 않게 그 순서로 고른다. 하나도 없으면 .bash_profile을 만든다.
      if [ "$(uname -s)" = Darwin ]; then
        for rf_name in .bash_profile .bash_login .profile; do
          if [ -f "$HOME/$rf_name" ]; then printf '%s\n' "$HOME/$rf_name"; return 0; fi
        done
        printf '%s\n' "$HOME/.bash_profile"
      else
        printf '%s\n' "$HOME/.bashrc"
      fi
      ;;
    zsh) printf '%s\n' "${ZDOTDIR:-$HOME}/.zshrc" ;;
    fish) printf '%s\n' "${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish" ;;
    *) return 1 ;;
  esac
}

# add_source_line RC SHELL SCRIPT
add_source_line() {
  as_rc=$1
  as_shell=$2
  as_script=$3
  if [ "$as_shell" = fish ]; then as_q=$(quote_fish "$as_script"); else as_q=$(quote_sh "$as_script"); fi
  if [ -f "$as_rc" ] && { grep -Fq -- "$as_script" "$as_rc" || grep -Fq -- "$as_q" "$as_rc"; }; then
    say "  $as_rc 에 이미 hdir 항목이 있습니다."
    return 0
  fi
  if [ -f "$as_rc" ]; then
    backup_file "$as_rc" || return 1
    if [ -s "$as_rc" ] && [ -n "$(tail -c 1 "$as_rc")" ]; then printf '\n' >>"$as_rc"; fi
  else
    mkdir -p -- "$(dirname -- "$as_rc")" || return 1
  fi
  printf '# hdir shell integration\nsource %s\n' "$as_q" >>"$as_rc" || return 1
  say "  $as_rc 에 추가했습니다. 새 셸에서 h 로 실행하세요."
}

setup_shell() {
  ss_shell=$(basename -- "${SHELL:-}")
  if ! ss_rc=$(rc_for "$ss_shell"); then
    say "[5] 셸 통합: '${SHELL:-}' 는 지원하지 않습니다 (bash, zsh, fish). README의 '셸 통합'을 보세요."
    return 0
  fi
  ss_root=$(repo_root) || return 1
  if ask "[5] $ss_rc 에 h 명령(shell/hdir.$ss_shell)을 추가할까요?" y; then
    add_source_line "$ss_rc" "$ss_shell" "$ss_root/shell/hdir.$ss_shell"
  fi
}

# ---- 실행 ------------------------------------------------------------------

usage() { sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'; }

main() {
  trap cleanup_tmp EXIT
  trap 'cleanup_tmp; exit 130' INT
  trap 'cleanup_tmp; exit 143' TERM
  while [ $# -gt 0 ]; do
    case $1 in
      -y | --yes) YES=1 ;;
      --skip-build) SKIP_BUILD=1 ;;
      --no-font) NO_FONT=1 ;;
      --no-terminal-font) NO_TERMINAL_FONT=1 ;;
      --no-shell) NO_SHELL=1 ;;
      --icons-nerd) ICONS_NERD=1 ;;
      --font-archive)
        [ $# -ge 2 ] || { say '--font-archive에는 경로가 필요합니다.'; exit 2; }
        FONT_ARCHIVE=$2
        shift
        ;;
      --font-archive=*) FONT_ARCHIVE=${1#--font-archive=} ;;
      -h | --help) usage; exit 0 ;;
      *) say "알 수 없는 옵션: $1"; exit 2 ;;
    esac
    shift
  done

  if [ "${HDIR_INSTALL_TEST_NO_SYSTEM:-}" = 1 ] && [ "$SKIP_BUILD" = 0 ] && [ -z "${HDIR_INSTALL_TEST_CARGO:-}" ]; then
    say 'HDIR_INSTALL_TEST_NO_SYSTEM에서는 실제 cargo install을 하지 않습니다. --skip-build를 주세요.'
    exit 2
  fi
  if [ "$SKIP_BUILD" = 0 ]; then install_hdir; else say '[1] hdir 설치: 건너뜀 (--skip-build)'; fi

  font_ready=0
  if [ "$NO_FONT" = 1 ]; then
    say '[2] 글꼴: 건너뜀 (--no-font)'
  elif ask "[2] 아이콘 글꼴 '$FONT_FAMILY' (Nerd Fonts $FONT_VERSION, OFL)를 설치할까요?" y; then
    if install_font; then font_ready=1; fi
  fi

  if [ "$font_ready" = 1 ]; then
    if [ "$NO_TERMINAL_FONT" = 1 ]; then say '[3] 터미널 글꼴: 건너뜀 (--no-terminal-font)'; else terminal_font_help; fi
    say '[4] hdir의 icons = "auto"는 Windows Terminal만 감지하므로 여기서는 "nerd"로 켜야 합니다.'
    if [ "$ICONS_NERD" = 1 ] || ask "config.toml에 icons = \"nerd\"를 설정할까요?" y; then
      set_icons_nerd "$(config_path)" || FAILED=1
    fi
  fi

  if [ "$NO_SHELL" = 1 ]; then say '[5] 셸 통합: 건너뜀 (--no-shell)'; else setup_shell || FAILED=1; fi

  if [ "$FAILED" = 1 ]; then say '일부 단계가 실패했습니다.'; exit 1; fi
  say '끝났습니다.'
}

if [ "${HDIR_INSTALL_SOURCE_ONLY:-}" = 1 ]; then
  say 'HDIR_INSTALL_SOURCE_ONLY=1: 함수만 읽고 아무것도 실행하지 않습니다 (테스트 전용).' >&2
else
  main "$@"
fi
