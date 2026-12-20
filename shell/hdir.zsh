# hdir shell integration for zsh: `h` runs hdir and cd's to the directory the
# active panel was showing when you quit. Quit without cd (Shift+F10 / Ctrl+X)
# leaves you where you were.
#
# Install: add to ~/.zshrc
#   source /path/to/hdir/shell/hdir.zsh
_hdir_load_aliases() {
  local cfg="${XDG_CONFIG_HOME:-$HOME/.config}/hdir/aliases.sh"
  [[ -f $cfg ]] && source "$cfg"
}
_hdir_load_aliases

h() {
  local tmp dir rc
  tmp=$(mktemp -t hdir.XXXXXX) || return
  command hdir --cwd-file "$tmp" "$@"
  rc=$?
  # The sentinel keeps trailing newlines, which $(...) would strip.
  dir=$(cat -- "$tmp"; printf x)
  dir=${dir%x}
  rm -f -- "$tmp"
  if [[ -n $dir && -d $dir && $dir != "$PWD" ]]; then
    cd -- "$dir"
  fi
  _hdir_load_aliases
  return $rc
}
