# hdir shell integration for fish: `h` runs hdir and cd's to the directory the
# active panel was showing when you quit. Quit without cd (Shift+F10 / Ctrl+X)
# leaves you where you were.
#
# Install: add to ~/.config/fish/config.fish
#   source /path/to/hdir/shell/hdir.fish
function _hdir_load_aliases
    set -l cfg_root $XDG_CONFIG_HOME
    if test -z "$cfg_root"
        set cfg_root "$HOME/.config"
    end
    set -l cfg "$cfg_root/hdir/aliases.fish"
    if test -f "$cfg"
        source "$cfg"
    end
end
_hdir_load_aliases

function h
    set -l tmp (command mktemp -t hdir.XXXXXX); or return
    command hdir --cwd-file $tmp $argv
    set -l rc $status
    set -l dir (command cat -- $tmp | string collect --no-trim-newlines)
    command rm -f -- $tmp
    if test -n "$dir"; and test -d "$dir"; and test "$dir" != "$PWD"
        cd -- $dir
    end
    _hdir_load_aliases
    return $rc
end
