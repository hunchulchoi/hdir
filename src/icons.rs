//! Optional file-type icons (Nerd Font v3 glyphs) for the file lists.
//!
//! Pure mapping from an entry to a glyph. Every glyph is a single cell wide
//! (Nerd Font private-use codepoints are width 1 in `unicode-width`). Every
//! icon string already ends in one space, so it always takes 2 cells and a
//! list row just puts it in front of the name.

use crate::panel::EntryKind;

/// Cells an icon plus its trailing space take in a list row.
pub const ICON_CELLS: usize = 2;

/// Whether the file lists show icons: the `icons` config value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconMode {
    /// On only when the terminal font is known to be a Nerd Font
    /// ([`crate::nerdfont::resolve`]).
    #[default]
    Auto,
    /// Always on.
    Nerd,
    /// Always off.
    None,
}

/// Config value: `auto` (default, also empty), `nerd` or `none`,
/// case-insensitive.
pub fn parse_setting(v: &str) -> Result<IconMode, String> {
    match v.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Ok(IconMode::Auto),
        "none" => Ok(IconMode::None),
        "nerd" => Ok(IconMode::Nerd),
        _ => Err(format!(
            "{}: {v}",
            crate::i18n::t(
                "icons 값은 auto, nerd, none 중 하나여야 함",
                "icons must be auto, nerd or none"
            )
        )),
    }
}

// Nerd Font v3 codepoints (https://www.nerdfonts.com/cheat-sheet). Avoided the
// nf-mdi range, which moved in v3; nf-md-* (U+F0001..) are the stable ones.
const FOLDER: &str = "\u{f07b} "; // nf-fa-folder
const PARENT: &str = "\u{e5fe} "; // nf-custom-folder_open
const FOLDER_GIT: &str = "\u{e5fb} "; // nf-custom-folder_git
const LINK_FILE: &str = "\u{f481} "; // nf-oct-file_symlink_file
const LINK_DIR: &str = "\u{f482} "; // nf-oct-file_symlink_directory
const FILE: &str = "\u{f016} "; // nf-fa-file_o
const EXEC: &str = "\u{f489} "; // nf-oct-terminal
const ARCHIVE: &str = "\u{f410} "; // nf-oct-file_zip
const IMAGE: &str = "\u{f1c5} "; // nf-fa-file_image_o
const AUDIO: &str = "\u{f1c7} "; // nf-fa-file_audio_o
const VIDEO: &str = "\u{f1c8} "; // nf-fa-file_video_o
const PDF: &str = "\u{f1c1} "; // nf-fa-file_pdf_o
const WORD: &str = "\u{f1c2} "; // nf-fa-file_word_o
const EXCEL: &str = "\u{f1c3} "; // nf-fa-file_excel_o
const POWERPOINT: &str = "\u{f1c4} "; // nf-fa-file_powerpoint_o
const TEXT: &str = "\u{f0f6} "; // nf-fa-file_text_o
const MARKDOWN: &str = "\u{e73e} "; // nf-dev-markdown
const RUST: &str = "\u{e7a8} "; // nf-dev-rust
const PYTHON: &str = "\u{e73c} "; // nf-dev-python
const JAVASCRIPT: &str = "\u{e74e} "; // nf-dev-javascript
const TYPESCRIPT: &str = "\u{e628} "; // nf-seti-typescript
const REACT: &str = "\u{e7ba} "; // nf-dev-react
const GO: &str = "\u{e627} "; // nf-seti-go
const JAVA: &str = "\u{e738} "; // nf-dev-java
const C: &str = "\u{e61e} "; // nf-custom-c
const CPP: &str = "\u{e61d} "; // nf-custom-cpp
const CSHARP: &str = "\u{f031b} "; // nf-md-language_csharp
const RUBY: &str = "\u{e739} "; // nf-dev-ruby
const PHP: &str = "\u{e73d} "; // nf-dev-php
const SHELL: &str = "\u{e795} "; // nf-dev-terminal
const POWERSHELL: &str = "\u{f0a0a} "; // nf-md-powershell
const HTML: &str = "\u{e736} "; // nf-dev-html5
const CSS: &str = "\u{e749} "; // nf-dev-css3
const JSON: &str = "\u{e60b} "; // nf-seti-json
const CONFIG: &str = "\u{e615} "; // nf-seti-config
const YAML: &str = "\u{e6a8} "; // nf-seti-yml
const XML: &str = "\u{f05c0} "; // nf-md-xml
const SQL: &str = "\u{e706} "; // nf-dev-database
const LUA: &str = "\u{e620} "; // nf-seti-lua
const DOCKER: &str = "\u{e7b0} "; // nf-dev-docker
const MAKE: &str = "\u{e673} "; // nf-seti-makefile
const BOOK: &str = "\u{f02d} "; // nf-fa-book
const LICENSE: &str = "\u{f0a3} "; // nf-fa-certificate
const GIT: &str = "\u{e702} "; // nf-dev-git

// OS icons for the top-left host badge (HDIR-545), each ending with one space.
const OS_MACOS: &str = "\u{f179} "; // nf-fa-apple
const OS_WINDOWS: &str = "\u{f17a} "; // nf-fa-windows
const OS_UBUNTU: &str = "\u{f31b} "; // nf-linux-ubuntu
const OS_DEBIAN: &str = "\u{f306} "; // nf-linux-debian
const OS_FEDORA: &str = "\u{f30a} "; // nf-linux-fedora
const OS_ROCKY: &str = "\u{f32b} "; // nf-linux-rocky_linux
const OS_REDHAT: &str = "\u{f316} "; // nf-linux-redhat
const OS_CENTOS: &str = "\u{f304} "; // nf-linux-centos
const OS_ARCH: &str = "\u{f303} "; // nf-linux-archlinux
const OS_ALPINE: &str = "\u{f300} "; // nf-linux-alpine
const OS_OPENSUSE: &str = "\u{f314} "; // nf-linux-opensuse
const OS_NIXOS: &str = "\u{f313} "; // nf-linux-nixos
const OS_MINT: &str = "\u{f30e} "; // nf-linux-linuxmint
const OS_MANJARO: &str = "\u{f312} "; // nf-linux-manjaro
const OS_GENTOO: &str = "\u{f30d} "; // nf-linux-gentoo
const OS_KALI: &str = "\u{f327} "; // nf-linux-kali_linux
const OS_FREEBSD: &str = "\u{f30c} "; // nf-linux-freebsd
const OS_LINUX: &str = "\u{f17c} "; // nf-fa-linux

/// Every OS icon glyph (each followed by a trailing space) for font coverage tests.
pub const ALL_OS_ICONS: &[&str] = &[
    OS_MACOS,
    OS_WINDOWS,
    OS_UBUNTU,
    OS_DEBIAN,
    OS_FEDORA,
    OS_ROCKY,
    OS_REDHAT,
    OS_CENTOS,
    OS_ARCH,
    OS_ALPINE,
    OS_OPENSUSE,
    OS_NIXOS,
    OS_MINT,
    OS_MANJARO,
    OS_GENTOO,
    OS_KALI,
    OS_FREEBSD,
    OS_LINUX,
];

/// Map a normalized OS / Linux distro id (or display name) to its Nerd Font icon.
pub fn os_icon(id: &str) -> Option<&'static str> {
    match id.trim().to_ascii_lowercase().as_str() {
        "macos" | "darwin" => Some(OS_MACOS),
        "windows" => Some(OS_WINDOWS),
        "ubuntu" => Some(OS_UBUNTU),
        "debian" => Some(OS_DEBIAN),
        "fedora" => Some(OS_FEDORA),
        "rocky" | "rocky linux" => Some(OS_ROCKY),
        "rhel" | "redhat" | "red hat" | "red hat enterprise linux" => Some(OS_REDHAT),
        "centos" | "centos linux" | "centos stream" => Some(OS_CENTOS),
        "arch" | "archlinux" | "arch linux" => Some(OS_ARCH),
        "alpine" | "alpine linux" => Some(OS_ALPINE),
        "opensuse" | "opensuse-leap" | "opensuse-tumbleweed" | "sles" | "suse" => Some(OS_OPENSUSE),
        "nixos" => Some(OS_NIXOS),
        "linuxmint" | "mint" | "linux mint" => Some(OS_MINT),
        "manjaro" => Some(OS_MANJARO),
        "gentoo" => Some(OS_GENTOO),
        "kali" | "kali gnu/linux" => Some(OS_KALI),
        "freebsd" => Some(OS_FREEBSD),
        "linux" => Some(OS_LINUX),
        _ => None,
    }
}

/// Resolve the Linux distribution icon from `/etc/os-release` (`ID` first, then
/// each token of `ID_LIKE`, falling back to the generic penguin).
pub fn os_icon_from_release(os_release: &str) -> &'static str {
    let field = |key: &str| {
        os_release
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .map(|v| v.trim().trim_matches(['"', '\'']))
            .filter(|v| !v.is_empty())
    };
    if let Some(id) = field("ID=")
        && let Some(icon) = os_icon(id)
    {
        return icon;
    }
    if let Some(like) = field("ID_LIKE=") {
        for tok in like.split_whitespace() {
            if let Some(icon) = os_icon(tok) {
                return icon;
            }
        }
    }
    OS_LINUX
}

/// Icon for a folder name that is special by itself.
fn dir_by_name(name: &str) -> Option<&'static str> {
    name.eq_ignore_ascii_case(".git").then_some(FOLDER_GIT)
}

/// Icon for a file whose whole (lowercase) name is special. README and
/// LICENSE only count as bare names or with a doc extension, so `readme_gen.py`
/// keeps its language icon.
fn file_by_name(lower: &str) -> Option<&'static str> {
    Some(match lower {
        ".gitignore" | ".gitattributes" | ".gitmodules" => GIT,
        "cargo.toml" | "cargo.lock" => RUST,
        "dockerfile" => DOCKER,
        "makefile" | "gnumakefile" => MAKE,
        "readme" | "readme.md" | "readme.txt" | "readme.rst" => BOOK,
        "license" | "license.md" | "license.txt" | "licence" | "licence.md" | "licence.txt"
        | "copying" => LICENSE,
        _ => return None,
    })
}

/// Icon for an extension (lowercase, no dot).
fn by_ext(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "egg" | "rar" | "zst" => ARCHIVE,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "svg" | "webp" | "ico" => IMAGE,
        "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "opus" => AUDIO,
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "flv" => VIDEO,
        "pdf" => PDF,
        "doc" | "docx" => WORD,
        "xls" | "xlsx" => EXCEL,
        "ppt" | "pptx" => POWERPOINT,
        "txt" => TEXT,
        "md" => MARKDOWN,
        "rs" => RUST,
        "py" => PYTHON,
        "js" => JAVASCRIPT,
        "ts" => TYPESCRIPT,
        "tsx" | "jsx" => REACT,
        "go" => GO,
        "java" => JAVA,
        "c" | "h" => C,
        "cpp" | "cc" | "cxx" | "hpp" => CPP,
        "cs" => CSHARP,
        "rb" => RUBY,
        "php" => PHP,
        "sh" | "bash" | "zsh" => SHELL,
        "ps1" => POWERSHELL,
        "html" | "htm" => HTML,
        "css" => CSS,
        "json" => JSON,
        "toml" => CONFIG,
        "yaml" | "yml" => YAML,
        "xml" => XML,
        "sql" => SQL,
        "lua" => LUA,
        "exe" | "bat" | "cmd" | "com" => EXEC,
        _ => return None,
    })
}

/// The icon for an entry, with its trailing space: `mode` is the unix
/// permission/mode word (only its execute bits matter).
pub fn icon_for(kind: &EntryKind, name: &str, mode: u32) -> &'static str {
    match kind {
        EntryKind::Parent => return PARENT,
        EntryKind::Symlink {
            target_is_dir: true,
        } => return LINK_DIR,
        EntryKind::Symlink { .. } => return LINK_FILE,
        EntryKind::Dir => return dir_by_name(name).unwrap_or(FOLDER),
        EntryKind::File => {}
    }
    let lower = name.to_lowercase();
    if let Some(i) = file_by_name(&lower) {
        return i;
    }
    let ext = match lower.rfind('.') {
        Some(i) if i > 0 => &lower[i + 1..],
        _ => "",
    };
    by_ext(ext).unwrap_or(if mode & 0o111 != 0 { EXEC } else { FILE })
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    fn file(name: &str) -> &'static str {
        icon_for(&EntryKind::File, name, 0o644)
    }

    #[test]
    fn setting_values() {
        assert_eq!(parse_setting("nerd"), Ok(IconMode::Nerd));
        assert_eq!(parse_setting(" NERD "), Ok(IconMode::Nerd));
        assert_eq!(parse_setting("none"), Ok(IconMode::None));
        assert_eq!(parse_setting(""), Ok(IconMode::Auto));
        assert_eq!(parse_setting("auto"), Ok(IconMode::Auto));
        assert_eq!(parse_setting("AUTO"), Ok(IconMode::Auto));
        assert!(parse_setting("emoji").is_err());
    }

    #[test]
    fn kinds_have_their_own_icons() {
        let dir = icon_for(&EntryKind::Dir, "src", 0o755);
        let up = icon_for(&EntryKind::Parent, "..", 0o755);
        let link = icon_for(
            &EntryKind::Symlink {
                target_is_dir: false,
            },
            "l",
            0o777,
        );
        let dlink = icon_for(
            &EntryKind::Symlink {
                target_is_dir: true,
            },
            "l",
            0o777,
        );
        assert_eq!(dir, "\u{f07b} ");
        assert_eq!(up, "\u{e5fe} ");
        assert_eq!(link, "\u{f481} ");
        assert_eq!(dlink, "\u{f482} ");
        assert_eq!(file("plain"), "\u{f016} ");
    }

    #[test]
    fn executables_by_mode_bit_or_windows_extension() {
        assert_eq!(icon_for(&EntryKind::File, "run", 0o755), "\u{f489} ");
        assert_eq!(file("setup.EXE"), "\u{f489} ");
        assert_eq!(file("a.bat"), "\u{f489} ");
        assert_eq!(file("a.cmd"), "\u{f489} ");
        assert_eq!(file("a.com"), "\u{f489} ");
        // A known language keeps its icon even with the x bit set.
        assert_eq!(icon_for(&EntryKind::File, "t.py", 0o755), file("t.py"));
    }

    #[test]
    fn extensions_are_case_insensitive_and_grouped() {
        for e in [
            "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "egg", "rar", "zst",
        ] {
            assert_eq!(file(&format!("a.{e}")), "\u{f410} ", "{e}");
        }
        assert_eq!(file("A.ZIP"), "\u{f410} ");
        for e in ["png", "jpg", "jpeg", "gif", "bmp", "svg", "webp", "ico"] {
            assert_eq!(file(&format!("a.{e}")), "\u{f1c5} ", "{e}");
        }
        assert_eq!(file("a.JPG"), "\u{f1c5} ");
        for e in ["mp3", "flac", "wav", "ogg", "m4a"] {
            assert_eq!(file(&format!("a.{e}")), "\u{f1c7} ", "{e}");
        }
        for e in ["mp4", "mkv", "avi", "mov", "webm"] {
            assert_eq!(file(&format!("a.{e}")), "\u{f1c8} ", "{e}");
        }
    }

    #[test]
    fn documents() {
        assert_eq!(file("a.pdf"), "\u{f1c1} ");
        assert_eq!(file("a.doc"), "\u{f1c2} ");
        assert_eq!(file("a.docx"), "\u{f1c2} ");
        assert_eq!(file("a.xls"), "\u{f1c3} ");
        assert_eq!(file("a.xlsx"), "\u{f1c3} ");
        assert_eq!(file("a.ppt"), "\u{f1c4} ");
        assert_eq!(file("a.pptx"), "\u{f1c4} ");
        assert_eq!(file("a.txt"), "\u{f0f6} ");
        assert_eq!(file("a.md"), "\u{e73e} ");
    }

    #[test]
    fn code_languages() {
        let cases = [
            ("rs", "\u{e7a8} "),
            ("py", "\u{e73c} "),
            ("js", "\u{e74e} "),
            ("ts", "\u{e628} "),
            ("tsx", "\u{e7ba} "),
            ("jsx", "\u{e7ba} "),
            ("go", "\u{e627} "),
            ("java", "\u{e738} "),
            ("c", "\u{e61e} "),
            ("h", "\u{e61e} "),
            ("cpp", "\u{e61d} "),
            ("cs", "\u{f031b} "),
            ("rb", "\u{e739} "),
            ("php", "\u{e73d} "),
            ("sh", "\u{e795} "),
            ("ps1", "\u{f0a0a} "),
            ("html", "\u{e736} "),
            ("css", "\u{e749} "),
            ("json", "\u{e60b} "),
            ("toml", "\u{e615} "),
            ("yaml", "\u{e6a8} "),
            ("yml", "\u{e6a8} "),
            ("xml", "\u{f05c0} "),
            ("sql", "\u{e706} "),
            ("lua", "\u{e620} "),
        ];
        for (e, want) in cases {
            assert_eq!(file(&format!("x.{e}")), want, "{e}");
        }
    }

    #[test]
    fn special_names_beat_extensions() {
        assert_eq!(icon_for(&EntryKind::Dir, ".git", 0o755), "\u{e5fb} ");
        assert_eq!(icon_for(&EntryKind::Dir, ".GIT", 0o755), "\u{e5fb} ");
        assert_eq!(file("Cargo.toml"), "\u{e7a8} ");
        assert_eq!(file("Cargo.lock"), "\u{e7a8} ");
        assert_eq!(file("Dockerfile"), "\u{e7b0} ");
        assert_eq!(file("Makefile"), "\u{e673} ");
        assert_eq!(file("README.md"), "\u{f02d} ");
        assert_eq!(file("README"), "\u{f02d} ");
        assert_eq!(file("LICENSE"), "\u{f0a3} ");
        assert_eq!(file("LICENSE-MIT"), "\u{f016} ");
        assert_eq!(file(".gitignore"), "\u{e702} ");
    }

    #[test]
    fn special_file_names_do_not_apply_to_folders() {
        for n in [
            "LICENSES",
            "readme",
            "Cargo.toml",
            "Makefile",
            "Dockerfile",
            "README.md",
        ] {
            assert_eq!(icon_for(&EntryKind::Dir, n, 0o755), "\u{f07b} ", "{n}");
        }
        assert_eq!(icon_for(&EntryKind::Dir, ".gitignore", 0o755), "\u{f07b} ");
    }

    #[test]
    fn a_git_file_is_an_ordinary_file() {
        // worktrees and submodules have a `.git` file, not a folder
        assert_eq!(file(".git"), "\u{f016} ");
        assert_eq!(icon_for(&EntryKind::File, ".git", 0o755), "\u{f489} ");
    }

    #[test]
    fn readme_and_license_match_whole_doc_names_only() {
        for n in [
            "README",
            "readme.md",
            "README.txt",
            "README.rst",
            "LICENSE",
            "License.md",
            "LICENSE.txt",
            "LICENCE",
            "COPYING",
        ] {
            let want = if n.to_lowercase().starts_with("read") {
                "\u{f02d} "
            } else {
                "\u{f0a3} "
            };
            assert_eq!(file(n), want, "{n}");
        }
        assert_eq!(file("readme_gen.py"), "\u{e73c} ");
        assert_eq!(file("licensecheck.sh"), "\u{e795} ");
        assert_eq!(file("README.py"), "\u{e73c} ");
        assert_eq!(file("LICENSE-MIT"), "\u{f016} ");
    }

    #[test]
    fn unknown_and_odd_names_fall_back() {
        assert_eq!(file("noext"), "\u{f016} ");
        assert_eq!(file("a.unknownext"), "\u{f016} ");
        assert_eq!(file("trailing."), "\u{f016} ");
        assert_eq!(file("한글 파일 'q'.xyz"), "\u{f016} ");
        assert_eq!(file("한글 문서.PDF"), "\u{f1c1} ");
        assert_eq!(file(".rs"), "\u{f016} ");
    }

    #[test]
    fn every_icon_is_one_cell_wide() {
        let kinds = [
            EntryKind::Parent,
            EntryKind::Dir,
            EntryKind::File,
            EntryKind::Symlink {
                target_is_dir: true,
            },
            EntryKind::Symlink {
                target_is_dir: false,
            },
        ];
        let names = [
            "a.zip", "a.png", "a.mp3", "a.mp4", "a.pdf", "a.cs", "a.ps1", "a.xml", "run", ".git",
        ];
        for k in &kinds {
            for n in names {
                let i = icon_for(k, n, 0o755);
                assert_eq!(i.width(), ICON_CELLS, "{k:?} {n}");
                assert!(i.ends_with(' '), "{k:?} {n}");
            }
        }
    }

    #[test]
    fn os_icons_are_two_cells_wide_and_resolve_id_then_id_like() {
        for icon in ALL_OS_ICONS {
            assert_eq!(icon.width(), ICON_CELLS, "{icon:?}");
            assert!(icon.ends_with(' '), "{icon:?}");
        }
        assert_eq!(os_icon("macOS"), Some(OS_MACOS));
        assert_eq!(os_icon("Windows"), Some(OS_WINDOWS));
        assert_eq!(
            os_icon_from_release("ID=ubuntu\nID_LIKE=debian\n"),
            OS_UBUNTU
        );
        assert_eq!(
            os_icon_from_release("ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n"),
            OS_ROCKY
        );
        assert_eq!(
            os_icon_from_release("ID=almalinux\nID_LIKE=\"rhel centos fedora\"\n"),
            OS_REDHAT
        );
        assert_eq!(
            os_icon_from_release("ID=pop\nID_LIKE=\"ubuntu debian\"\n"),
            OS_UBUNTU
        );
        assert_eq!(os_icon_from_release("ID=customos\n"), OS_LINUX);
        assert_eq!(os_icon_from_release(""), OS_LINUX);
    }
}
