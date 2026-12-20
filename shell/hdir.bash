# hdir shell integration for bash: `h` runs hdir and cd's to the directory the
# active panel was showing when you quit. Quit without cd (Shift+F10 / Ctrl+X)
# leaves you where you were.
#
# Install: add to ~/.bashrc
#   source /path/to/hdir/shell/hdir.bash
# Load the aliases hdir keeps (Alt+A). Always succeeds: a missing file, or a
# failing one, must not end a profile that runs under `set -e`, nor change the
# exit code `h` returns.
_hdir_load_aliases() {
  local cfg="${XDG_CONFIG_HOME:-${HOME:-}/.config}/hdir/aliases.sh"
  # Git Bash: hdir (a Windows program) keeps its files in %APPDATA%\hdir
  if [[ ! -f $cfg && -n ${APPDATA:-} ]]; then
    cfg="$APPDATA/hdir/aliases.sh"
  fi
  if [[ -f $cfg ]]; then
    # bash 3.2 (macOS) obeys `set -e` inside `source` even before `||`
    case $- in
      *e*) set +e; source "$cfg"; set -e ;;
      *) source "$cfg" ;;
    esac
  fi
  return 0
}
_hdir_load_aliases

h() {
  local tmp dir rc
  tmp=$(command mktemp -t hdir.XXXXXX) || return
  command hdir --cwd-file "$tmp" "$@"
  rc=$?
  # The sentinel keeps trailing newlines, which $(...) would strip.
  dir=$(command cat -- "$tmp"; printf x)
  dir=${dir%x}
  command rm -f -- "$tmp"
  if [[ -n $dir && -d $dir && $dir != "$PWD" ]]; then
    cd -- "$dir" || return
  fi
  _hdir_load_aliases
  return $rc
}
