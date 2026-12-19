//! Which font files the GUI loads. Pure: the caller says which files exist.

use std::path::{Path, PathBuf};

/// The files to load and what they mean for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontChoice {
    /// Regular faces in fallback order; the first one sets the cell size.
    pub regular: Vec<PathBuf>,
    /// Bold faces, may be empty (bold is then faked).
    pub bold: Vec<PathBuf>,
    /// The last fallback (Malgun Gothic) for a family that has Hangul itself.
    /// 13 MB: read only when a character is missing from every font before it.
    pub lazy: Option<PathBuf>,
    /// The main font is a Nerd Font, so `icons = auto` means on.
    pub nerd: bool,
}

/// A font family hdir knows how to use.
struct Family {
    regular: &'static [&'static str],
    bold: &'static [&'static str],
    nerd: bool,
    /// Has Hangul glyphs itself: Malgun Gothic is then only a lazy fallback;
    /// otherwise it is loaded up front.
    hangul: bool,
}

/// In order of preference. D2Coding Nerd Font is OFL licensed; nothing is
/// bundled, the files are the user's own installs.
const FAMILIES: [Family; 3] = [
    Family {
        regular: &["D2KodingLigatureNerdFontMono-Regular.ttf"],
        bold: &["D2KodingLigatureNerdFontMono-Bold.ttf"],
        nerd: true,
        hangul: true,
    },
    Family {
        regular: &["D2Coding.ttf", "D2Coding-Ver1.3.2-20180524-all.ttc"],
        bold: &[],
        nerd: false,
        hangul: true,
    },
    Family {
        regular: &["consola.ttf"],
        bold: &["consolab.ttf"],
        nerd: false,
        hangul: false,
    },
];

const HANGUL_FALLBACK: &str = "malgun.ttf";

/// Pick fonts. `local` and `system` are the per-user and system font folders
/// (either may be missing), `custom` is a file the user named, `exists` tells
/// whether a path is a readable file.
pub fn choose_fonts(
    local: Option<&Path>,
    system: Option<&Path>,
    custom: Option<&Path>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<FontChoice> {
    let dirs: Vec<&Path> = [local, system].into_iter().flatten().collect();
    let malgun = dirs
        .iter()
        .map(|d| d.join(HANGUL_FALLBACK))
        .find(|p| exists(p));
    // Malgun Gothic comes last for everything (even D2Coding lacks some
    // Hangul). Where the main font has none it is part of the list; otherwise
    // it is only named, and read when a character needs it.
    let with_fallback = |main: PathBuf, hangul: bool| {
        let mut regular = vec![main];
        if hangul {
            (regular, malgun.clone())
        } else {
            regular.extend(malgun.clone());
            (regular, None)
        }
    };

    if let Some(file) = custom.filter(|f| exists(f)) {
        let nerd = file
            .file_name()
            .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("nerd"));
        // an unknown font may lack Hangul, Nerd or not
        let (regular, lazy) = with_fallback(file.to_path_buf(), false);
        return Some(FontChoice {
            regular,
            bold: Vec::new(),
            lazy,
            nerd,
        });
    }
    for fam in &FAMILIES {
        for dir in &dirs {
            let Some(regular) = fam.regular.iter().map(|n| dir.join(n)).find(|p| exists(p)) else {
                continue;
            };
            let bold = fam
                .bold
                .iter()
                .map(|n| dir.join(n))
                .filter(|p| exists(p))
                .collect();
            let (regular, lazy) = with_fallback(regular, fam.hangul);
            return Some(FontChoice {
                regular,
                bold,
                lazy,
                nerd: fam.nerd,
            });
        }
    }
    None
}

/// Whether `icons = auto` may count the font as Nerd: only when the file that
/// is the Nerd Font was actually read (else a fallback became the main font).
pub fn effective_nerd(nerd: bool, main_loaded: bool) -> bool {
    nerd && main_loaded
}

/// Env var naming a font file to use instead of the installed ones.
pub const FONT_ENV: &str = "HDIR_GUI_FONT";

/// A note for the user when the font they named is not a readable file.
pub fn custom_font_problem(
    custom: Option<&Path>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<String> {
    let file = custom?;
    (!exists(file)).then(|| {
        format!(
            "{FONT_ENV}: {}: not a readable font file, using the installed fonts",
            file.display()
        )
    })
}

/// The per-user and system font folders from the environment.
pub fn font_dirs(env: &dyn Fn(&str) -> Option<String>) -> (Option<PathBuf>, Option<PathBuf>) {
    let get = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    (
        get("LOCALAPPDATA").map(|d| d.join("Microsoft/Windows/Fonts")),
        get("WINDIR").map(|d| d.join("Fonts")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn files(names: &[&str]) -> impl Fn(&Path) -> bool {
        let set: HashSet<PathBuf> = names.iter().map(|n| p(n)).collect();
        move |path| set.contains(path)
    }

    const LOCAL: &str = "L/Fonts";
    const SYS: &str = "C:/Windows/Fonts";

    fn choose(have: &[&str], custom: Option<&str>) -> Option<FontChoice> {
        let custom = custom.map(p);
        choose_fonts(
            Some(Path::new(LOCAL)),
            Some(Path::new(SYS)),
            custom.as_deref(),
            &files(have),
        )
    }

    #[test]
    fn user_installed_nerd_font_wins() {
        let c = choose(
            &[
                "L/Fonts/D2KodingLigatureNerdFontMono-Regular.ttf",
                "L/Fonts/D2KodingLigatureNerdFontMono-Bold.ttf",
                "C:/Windows/Fonts/consola.ttf",
            ],
            None,
        )
        .unwrap();
        assert!(c.nerd);
        assert_eq!(
            c.regular[0],
            p("L/Fonts/D2KodingLigatureNerdFontMono-Regular.ttf")
        );
        assert_eq!(
            c.bold,
            vec![p("L/Fonts/D2KodingLigatureNerdFontMono-Bold.ttf")]
        );
    }

    #[test]
    fn nerd_font_in_the_system_folder_counts_too() {
        let c = choose(
            &["C:/Windows/Fonts/D2KodingLigatureNerdFontMono-Regular.ttf"],
            None,
        )
        .unwrap();
        assert!(c.nerd);
    }

    #[test]
    fn d2coding_is_next_and_is_not_nerd() {
        let c = choose(
            &[
                "L/Fonts/D2Coding-Ver1.3.2-20180524-all.ttc",
                "C:/Windows/Fonts/consola.ttf",
            ],
            None,
        )
        .unwrap();
        assert!(!c.nerd);
        assert_eq!(
            c.regular[0],
            p("L/Fonts/D2Coding-Ver1.3.2-20180524-all.ttc")
        );
        // D2Coding has Hangul, but Malgun Gothic still comes last for what it lacks
        assert_eq!(c.regular.len(), 1, "no Malgun installed: nothing to add");
        assert_eq!(c.lazy, None);
        let c = choose(
            &[
                "L/Fonts/D2Coding-Ver1.3.2-20180524-all.ttc",
                "C:/Windows/Fonts/malgun.ttf",
            ],
            None,
        )
        .unwrap();
        // D2Coding has Hangul: Malgun is only a fallback read on demand
        assert_eq!(
            c.regular,
            vec![p("L/Fonts/D2Coding-Ver1.3.2-20180524-all.ttc")]
        );
        assert_eq!(c.lazy, Some(p("C:/Windows/Fonts/malgun.ttf")));
    }

    #[test]
    fn the_nerd_font_family_gets_malgun_last_too() {
        let c = choose(
            &[
                "L/Fonts/D2KodingLigatureNerdFontMono-Regular.ttf",
                "C:/Windows/Fonts/malgun.ttf",
            ],
            None,
        )
        .unwrap();
        assert!(c.nerd);
        assert_eq!(c.regular.len(), 1);
        assert_eq!(c.lazy, Some(p("C:/Windows/Fonts/malgun.ttf")));
    }

    #[test]
    fn consolas_gets_malgun_gothic_for_hangul() {
        let c = choose(
            &[
                "C:/Windows/Fonts/consola.ttf",
                "C:/Windows/Fonts/consolab.ttf",
                "C:/Windows/Fonts/malgun.ttf",
            ],
            None,
        )
        .unwrap();
        assert!(!c.nerd);
        // Consolas has no Hangul at all: Malgun is needed, so it is read up front
        assert_eq!(
            c.regular,
            vec![
                p("C:/Windows/Fonts/consola.ttf"),
                p("C:/Windows/Fonts/malgun.ttf")
            ]
        );
        assert_eq!(c.lazy, None);
        assert_eq!(c.bold, vec![p("C:/Windows/Fonts/consolab.ttf")]);
    }

    #[test]
    fn consolas_without_malgun_still_works() {
        let c = choose(&["C:/Windows/Fonts/consola.ttf"], None).unwrap();
        assert_eq!(c.regular, vec![p("C:/Windows/Fonts/consola.ttf")]);
        assert!(c.bold.is_empty());
    }

    #[test]
    fn nothing_installed_gives_none() {
        assert_eq!(choose(&[], None), None);
        // a Hangul font alone is no monospace main font
        assert_eq!(choose(&["C:/Windows/Fonts/malgun.ttf"], None), None);
    }

    #[test]
    fn a_custom_file_wins_and_is_nerd_by_its_name() {
        let c = choose(
            &[
                "D:/f/Hack Nerd Font Mono.ttf",
                "L/Fonts/D2KodingLigatureNerdFontMono-Regular.ttf",
            ],
            Some("D:/f/Hack Nerd Font Mono.ttf"),
        )
        .unwrap();
        assert_eq!(c.regular[0], p("D:/f/Hack Nerd Font Mono.ttf"));
        assert!(c.nerd);
        // Hack Nerd Font has no Hangul: the fallback is added anyway (here
        // there is no malgun, so nothing more)
        assert_eq!(c.regular.len(), 1);
        let c = choose(&["D:/f/Mono.ttf"], Some("D:/f/Mono.ttf")).unwrap();
        assert!(!c.nerd);
    }

    #[test]
    fn a_custom_font_always_gets_the_hangul_fallback() {
        let have = [
            "D:/f/Hack Nerd Font Mono.ttf",
            "D:/f/Mono.ttf",
            "C:/Windows/Fonts/malgun.ttf",
        ];
        for custom in ["D:/f/Hack Nerd Font Mono.ttf", "D:/f/Mono.ttf"] {
            let c = choose(&have, Some(custom)).unwrap();
            assert_eq!(
                c.regular,
                vec![p(custom), p("C:/Windows/Fonts/malgun.ttf")],
                "{custom}"
            );
        }
    }

    #[test]
    fn nerd_needs_the_main_font_to_be_read() {
        assert!(effective_nerd(true, true));
        assert!(!effective_nerd(true, false));
        assert!(!effective_nerd(false, true));
        assert!(!effective_nerd(false, false));
    }

    #[test]
    fn a_missing_custom_font_is_reported() {
        let have = files(&["D:/f/ok.ttf"]);
        assert_eq!(custom_font_problem(None, &have), None);
        assert_eq!(
            custom_font_problem(Some(Path::new("D:/f/ok.ttf")), &have),
            None
        );
        let msg = custom_font_problem(Some(Path::new("D:/f/없는 글꼴.ttf")), &have).unwrap();
        assert!(msg.contains("없는 글꼴.ttf"), "{msg}");
    }

    #[test]
    fn a_missing_custom_file_falls_back_to_the_list() {
        let c = choose(&["C:/Windows/Fonts/consola.ttf"], Some("D:/gone/Font.ttf")).unwrap();
        assert_eq!(c.regular[0], p("C:/Windows/Fonts/consola.ttf"));
    }

    #[test]
    fn font_dirs_come_from_the_environment() {
        let env = |k: &str| match k {
            "LOCALAPPDATA" => Some(r"C:\Users\x\AppData\Local".to_string()),
            "WINDIR" => Some(r"C:\Windows".to_string()),
            _ => None,
        };
        let (local, system) = font_dirs(&env);
        assert_eq!(
            local,
            Some(PathBuf::from(r"C:\Users\x\AppData\Local").join("Microsoft/Windows/Fonts"))
        );
        assert_eq!(system, Some(PathBuf::from(r"C:\Windows").join("Fonts")));
        assert_eq!(font_dirs(&|_| None), (None, None));
        assert_eq!(font_dirs(&|_| Some(String::new())), (None, None));
    }
}
