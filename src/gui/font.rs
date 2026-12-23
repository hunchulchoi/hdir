//! Which font files the GUI loads. Pure: the caller finds and loads them.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::i18n::{Lang, lang};

/// The files to load and what they mean for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontChoice<T> {
    /// Regular faces in fallback order; the first one sets the cell size.
    pub regular: Vec<T>,
    /// Bold faces, may be empty (bold is then faked).
    pub bold: Vec<T>,
    /// The last fallback, read only when a character is missing from every
    /// font before it: Malgun Gothic (13 MB) on Windows for a family that has
    /// Hangul itself; elsewhere the OS Hangul font, whatever the main font.
    /// Best first: the next one is read when one before it is unfit.
    pub lazy: Vec<PathBuf>,
    /// The main font is a Nerd Font, so `icons = auto` means on.
    pub nerd: bool,
}

/// How a file is to be loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Load {
    /// The file the user named: taken as it is (face 0, default instance).
    AsIs,
    /// A file the search found: its regular face and weight.
    Searched,
}

/// Which font folders and font names apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    Mac,
    /// Linux, and any other unix.
    Linux,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Linux
        }
    }
}

/// What is known about one face of a font file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Face {
    pub family: String,
    pub weight: u16,
    pub italic: bool,
}

/// The face of a collection to load.
pub fn pick_face(faces: &[Face]) -> u32 {
    let korean = |f: &Face| {
        f.family
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case("kr"))
    };
    // upright, then closest to regular, then Korean; the first of equals
    faces
        .iter()
        .zip(0u32..)
        .min_by_key(|(f, _)| (f.italic, f.weight.abs_diff(400), !korean(f)))
        .map_or(0, |(_, i)| i)
}

/// The entry of `listing` that is `name`: spelled the same, else the first
/// that differs only in ASCII case.
pub fn match_name<'a>(name: &str, listing: &'a [OsString]) -> Option<&'a OsString> {
    listing
        .iter()
        .find(|entry| *entry == name)
        .or_else(|| listing.iter().find(|e| e.eq_ignore_ascii_case(name)))
}

/// The message when no font is found: where it looked and for what.
pub fn not_found_message(os: Os, searched: &[PathBuf]) -> String {
    let folders = searched
        .iter()
        .map(|d| d.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let names = families(os)
        .iter()
        .flat_map(|f| f.regular)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    match lang() {
        Lang::Ko => format!(
            "고정폭 글꼴을 찾지 못했습니다.\n찾아본 폴더: {folders}\n찾아본 글꼴 파일: {names}\n{FONT_ENV}에 글꼴 파일 경로를 지정할 수 있습니다."
        ),
        Lang::En => format!(
            "no monospace font found.\nfolders searched: {folders}\nfont files looked for: {names}\nset {FONT_ENV} to a font file to use another one."
        ),
    }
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

const fn family(
    regular: &'static [&'static str],
    bold: &'static [&'static str],
    nerd: bool,
    hangul: bool,
) -> Family {
    Family {
        regular,
        bold,
        nerd,
        hangul,
    }
}

/// D2Coding Nerd Font is OFL licensed; nothing is bundled, the files are the
/// user's own installs.
const NERD: Family = family(
    &["D2KodingLigatureNerdFontMono-Regular.ttf"],
    &["D2KodingLigatureNerdFontMono-Bold.ttf"],
    true,
    true,
);

/// In order of preference. `hangul` only matters on Windows, for where Malgun
/// Gothic goes; macOS and Linux name their Hangul font for any main font.
const WINDOWS: &[Family] = &[
    NERD,
    family(
        &["D2Coding.ttf", "D2Coding-Ver1.3.2-20180524-all.ttc"],
        &[],
        false,
        true,
    ),
    family(&["consola.ttf"], &["consolab.ttf"], false, false),
];

const D2CODING: Family = family(
    &[
        "D2Coding.ttf",
        "D2Coding-Ver1.3.2-20180524-all.ttc",
        "D2Coding-Ver1.3.2-20180524.ttf",
    ],
    &[],
    false,
    true,
);

const MAC: &[Family] = &[
    NERD,
    D2CODING,
    family(&["Menlo.ttc"], &[], false, false),
    family(&["SFNSMono.ttf", "SF-Mono-Regular.otf"], &[], false, false),
    family(&["Monaco.ttf"], &[], false, false),
];

const LINUX: &[Family] = &[
    NERD,
    D2CODING,
    family(
        &["DejaVuSansMono.ttf"],
        &["DejaVuSansMono-Bold.ttf"],
        false,
        false,
    ),
    family(
        &["NotoSansMono-Regular.ttf"],
        &["NotoSansMono-Bold.ttf"],
        false,
        false,
    ),
    family(
        &["LiberationMono-Regular.ttf"],
        &["LiberationMono-Bold.ttf"],
        false,
        false,
    ),
    family(
        &[
            "UbuntuMono-R.ttf",
            "UbuntuMono-Regular.ttf",
            "UbuntuMono[wght].ttf",
        ],
        &["UbuntuMono-B.ttf", "UbuntuMono-Bold.ttf"],
        false,
        false,
    ),
];

fn families(os: Os) -> &'static [Family] {
    match os {
        Os::Windows => WINDOWS,
        Os::Mac => MAC,
        Os::Linux => LINUX,
    }
}

/// The Hangul fallbacks of macOS and Linux, best first.
fn hangul_fonts(os: Os) -> &'static [&'static str] {
    match os {
        Os::Windows => &[],
        Os::Mac => &["AppleSDGothicNeo.ttc", "AppleGothic.ttf"],
        // Regular files and collections, then variable ones (drawn at
        // weight 400), then the per-language files
        Os::Linux => &[
            "NotoSansCJK-Regular.ttc",
            "NotoSansCJK.ttc",
            "NotoSansCJK-VF.ttc",
            "NotoSansCJK-VF.otf.ttc",
            "NotoSansCJKkr-VF.otf",
            "NotoSansKR-VF.otf",
            "NotoSansCJKkr-Regular.otf",
            "NotoSansKR-Regular.otf",
            "NotoSansMonoCJK-Regular.ttc",
            "NotoSansMonoCJKkr-Regular.otf",
            "NanumGothicCoding.ttf",
            "NanumGothic.ttf",
        ],
    }
}

const HANGUL_FALLBACK: &str = "malgun.ttf";

/// Where the installed font `name` of folder `dir` is, if there is one.
pub type Find<'a> = &'a dyn Fn(&Path, &str) -> Option<PathBuf>;

/// Pick and load fonts. `dirs` are the folders to look in, in order of
/// preference (see [`font_dirs`]), `custom` is a file the user named (taken as
/// spelled), `find` looks up an installed font and `load` reads and checks a
/// file. A file that will not load gives way to the next candidate and `warn`
/// is told; no file is loaded twice.
pub fn choose_fonts<T>(
    os: Os,
    dirs: &[PathBuf],
    custom: Option<&Path>,
    find: Find,
    load: &mut dyn FnMut(&Path, Load) -> Result<T, String>,
    warn: &mut dyn FnMut(String),
) -> Option<FontChoice<T>> {
    let find_in = |name: &str| dirs.iter().find_map(|d| find(d, name));
    let malgun = (os == Os::Windows)
        .then(|| find_in(HANGUL_FALLBACK))
        .flatten();
    let hangul: Vec<PathBuf> = hangul_fonts(os)
        .iter()
        .flat_map(|n| dirs.iter().filter_map(move |d| find(d, n)))
        .collect();

    let mut broken = HashSet::new();
    let mut attempt = |path: &Path, how: Load| -> Option<T> {
        if broken.contains(path) {
            return None;
        }
        load(path, how)
            .map_err(|why| {
                let file = path.display();
                warn(match how {
                    Load::AsIs => crate::tr!(
                        "{FONT_ENV}: {file}: {why}, 설치된 글꼴을 씁니다",
                        "{FONT_ENV}: {file}: {why}, using the installed fonts"
                    ),
                    Load::Searched => {
                        crate::tr!("{file}: {why}, 건너뜁니다", "{file}: {why}, skipped")
                    }
                });
                broken.insert(path.to_path_buf());
            })
            .ok()
    };

    // the main font: its path, the font, its family's bold names, whether it
    // is a Nerd Font and whether it has Hangul of its own
    let users = custom.and_then(|file| {
        let font = attempt(file, Load::AsIs)?;
        let nerd = file
            .file_name()
            .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("nerd"));
        // an unknown font may lack Hangul, Nerd or not
        let bold: (&Path, &[&str]) = (Path::new(""), &[]);
        Some((file.to_path_buf(), font, bold, nerd, false))
    });
    let (path, main, (bold_dir, bold_names), nerd, has_hangul) = users.or_else(|| {
        families(os)
            .iter()
            .flat_map(|fam| dirs.iter().map(move |dir| (fam, dir)))
            .flat_map(|(fam, dir)| fam.regular.iter().map(move |name| (fam, dir, name)))
            .find_map(|(fam, dir, name)| {
                let path = find(dir, name)?;
                let font = attempt(&path, Load::Searched)?;
                let bold = (dir.as_path(), fam.bold);
                Some((path, font, bold, fam.nerd, fam.hangul))
            })
    })?;

    let mut regular = vec![main];
    let bold = bold_names
        .iter()
        .filter_map(|n| find(bold_dir, n))
        .filter_map(|p| attempt(&p, Load::Searched))
        .collect();
    // macOS and Linux always name their Hangul font (even D2Coding lacks
    // some glyphs); it costs nothing until a glyph is missing. Malgun Gothic
    // (Windows) comes last for everything: part of the list where the main
    // font has no Hangul, else only named.
    let mut lazy: Vec<PathBuf> = if has_hangul {
        malgun.into_iter().chain(hangul).collect()
    } else {
        let eager = malgun.filter(|m| *m != path);
        regular.extend(eager.and_then(|p| attempt(&p, Load::Searched)));
        hangul
    };
    // the main font again would add nothing; a folder may be listed twice
    let mut seen = HashSet::new();
    lazy.retain(|l| *l != path && !broken.contains(l) && seen.insert(l.clone()));
    Some(FontChoice {
        regular,
        bold,
        lazy,
        nerd,
    })
}

/// Env var naming a font file to use instead of the installed ones.
pub const FONT_ENV: &str = "HDIR_GUI_FONT";

/// The font folders of `os`, in order of preference.
pub fn font_dirs(
    os: Os,
    env: &dyn Fn(&str) -> Option<String>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let get = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    // like XDG: a relative HOME is ignored
    let home = home.filter(|h| h.to_string_lossy().starts_with('/'));
    let dirs = match os {
        Os::Windows => vec![
            get("LOCALAPPDATA").map(|d| d.join("Microsoft/Windows/Fonts")),
            get("WINDIR").map(|d| d.join("Fonts")),
        ],
        Os::Mac => vec![
            home.map(|h| h.join("Library/Fonts")),
            Some("/Library/Fonts".into()),
            Some("/System/Library/Fonts".into()),
        ],
        Os::Linux => {
            // XDG: a relative value is ignored (checked as text, so that this
            // answers the same on every platform)
            let data = env("XDG_DATA_HOME")
                .filter(|v| v.starts_with('/'))
                .map(PathBuf::from)
                .or_else(|| home.map(|h| h.join(".local/share")));
            vec![
                data.map(|d| d.join("fonts")),
                home.map(|h| h.join(".fonts")),
                Some("/usr/local/share/fonts".into()),
                Some("/usr/share/fonts".into()),
            ]
        }
    };
    dirs.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn files(names: &[&str]) -> impl Fn(&Path) -> bool {
        let set: HashSet<PathBuf> = names.iter().map(|n| p(n)).collect();
        move |path| set.contains(path)
    }

    /// Choose where the files that `exists` are all good fonts, each loaded
    /// as its own path.
    fn run(
        os: Os,
        dirs: &[PathBuf],
        custom: Option<&Path>,
        exists: &dyn Fn(&Path) -> bool,
    ) -> Option<FontChoice<PathBuf>> {
        choose_fonts(
            os,
            dirs,
            custom,
            &|d, n| Some(d.join(n)).filter(|p| exists(p)),
            &mut |path, _| {
                exists(path)
                    .then(|| path.to_path_buf())
                    .ok_or_else(|| "missing".to_string())
            },
            &mut |_| {},
        )
    }

    const LOCAL: &str = "L/Fonts";
    const SYS: &str = "C:/Windows/Fonts";

    fn choose(have: &[&str], custom: Option<&str>) -> Option<FontChoice<PathBuf>> {
        let custom = custom.map(p);
        run(
            Os::Windows,
            &[p(LOCAL), p(SYS)],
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
        assert!(c.lazy.is_empty());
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
        assert_eq!(c.lazy, vec![p("C:/Windows/Fonts/malgun.ttf")]);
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
        assert_eq!(c.lazy, vec![p("C:/Windows/Fonts/malgun.ttf")]);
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
        assert!(c.lazy.is_empty());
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
    fn a_missing_custom_file_falls_back_to_the_list() {
        let c = choose(&["C:/Windows/Fonts/consola.ttf"], Some("D:/gone/Font.ttf")).unwrap();
        assert_eq!(c.regular[0], p("C:/Windows/Fonts/consola.ttf"));
    }

    #[test]
    fn windows_folders_come_from_the_environment() {
        let env = |k: &str| match k {
            "LOCALAPPDATA" => Some(r"C:\Users\x\AppData\Local".to_string()),
            "WINDIR" => Some(r"C:\Windows".to_string()),
            "XDG_DATA_HOME" => Some("/data".to_string()),
            _ => None,
        };
        assert_eq!(
            font_dirs(Os::Windows, &env, Some(Path::new("/home/x"))),
            vec![
                PathBuf::from(r"C:\Users\x\AppData\Local").join("Microsoft/Windows/Fonts"),
                PathBuf::from(r"C:\Windows").join("Fonts"),
            ]
        );
        assert!(font_dirs(Os::Windows, &|_| None, None).is_empty());
        assert!(font_dirs(Os::Windows, &|_| Some(String::new()), None).is_empty());
    }

    #[test]
    fn mac_folders_are_the_users_then_the_machines() {
        assert_eq!(
            font_dirs(Os::Mac, &|_| None, Some(Path::new("/Users/x"))),
            vec![
                p("/Users/x").join("Library/Fonts"),
                p("/Library/Fonts"),
                p("/System/Library/Fonts"),
            ]
        );
        assert_eq!(
            font_dirs(Os::Mac, &|_| None, None),
            vec![p("/Library/Fonts"), p("/System/Library/Fonts")]
        );
    }

    #[test]
    fn linux_folders_follow_xdg() {
        let home = Some(Path::new("/home/x"));
        let expect = |data: PathBuf| {
            vec![
                data.join("fonts"),
                p("/home/x").join(".fonts"),
                p("/usr/local/share/fonts"),
                p("/usr/share/fonts"),
            ]
        };
        let default = expect(p("/home/x").join(".local/share"));
        assert_eq!(font_dirs(Os::Linux, &|_| None, home), default);
        // empty or relative XDG_DATA_HOME is ignored
        for bad in ["", "data"] {
            let env = |k: &str| (k == "XDG_DATA_HOME").then(|| bad.to_string());
            assert_eq!(font_dirs(Os::Linux, &env, home), default, "{bad:?}");
        }
        let env = |k: &str| (k == "XDG_DATA_HOME").then(|| "/data".to_string());
        assert_eq!(font_dirs(Os::Linux, &env, home), expect(p("/data")));
        assert_eq!(
            font_dirs(Os::Linux, &|_| None, None),
            vec![p("/usr/local/share/fonts"), p("/usr/share/fonts")]
        );
    }

    /// Choose among files in the folders `a` (preferred) and `b`.
    fn choose_on(os: Os, have: &[&str], custom: Option<&str>) -> Option<FontChoice<PathBuf>> {
        let custom = custom.map(p);
        let have: HashSet<PathBuf> = have.iter().map(|f| in_dir(f)).collect();
        let custom_path = custom.clone();
        let exists = move |path: &Path| have.contains(path) || custom_path.as_deref() == Some(path);
        run(os, &[p("a"), p("b")], custom.as_deref(), &exists)
    }

    /// `"a/x.ttf"` the way the chooser joins it.
    fn in_dir(file: &str) -> PathBuf {
        let (dir, name) = file.split_once('/').unwrap();
        p(dir).join(name)
    }

    #[test]
    fn d2coding_beats_the_os_monospace_font_on_mac_and_linux() {
        for (os, mono) in [(Os::Mac, "Menlo.ttc"), (Os::Linux, "DejaVuSansMono.ttf")] {
            let mono = format!("a/{mono}");
            for d2 in [
                "b/D2KodingLigatureNerdFontMono-Regular.ttf",
                "b/D2Coding-Ver1.3.2-20180524-all.ttc",
                "b/D2Coding.ttf",
                "b/D2Coding-Ver1.3.2-20180524.ttf",
            ] {
                let c = choose_on(os, &[&mono, d2], None).unwrap();
                assert_eq!(c.regular, vec![in_dir(d2)], "{os:?}");
            }
            let c = choose_on(os, &[&mono], None).unwrap();
            assert_eq!(c.regular, vec![in_dir(&mono)], "{os:?}");
        }
    }

    #[test]
    fn the_os_monospace_fonts_are_tried_in_order() {
        let mac = vec!["Menlo.ttc", "SFNSMono.ttf", "Monaco.ttf"];
        let linux = vec![
            "DejaVuSansMono.ttf",
            "NotoSansMono-Regular.ttf",
            "LiberationMono-Regular.ttf",
            "UbuntuMono-R.ttf",
        ];
        for (os, names) in [(Os::Mac, mac), (Os::Linux, linux)] {
            // the later name sits in the preferred folder: the family still decides
            for i in 0..names.len() {
                let have: Vec<String> = names[i..]
                    .iter()
                    .enumerate()
                    .map(|(j, n)| format!("{}/{n}", if j == 0 { "b" } else { "a" }))
                    .collect();
                let have: Vec<&str> = have.iter().map(String::as_str).collect();
                let c = choose_on(os, &have, None).expect(names[i]);
                assert_eq!(c.regular, vec![in_dir(have[0])]);
                assert!(!c.nerd);
            }
        }
        // SF Mono has two file names: there the folder decides
        let have = ["b/SFNSMono.ttf", "a/SF-Mono-Regular.otf"];
        let c = choose_on(Os::Mac, &have, None).unwrap();
        assert_eq!(c.regular, vec![in_dir("a/SF-Mono-Regular.otf")]);
        // Consolas and Malgun are not part of the mac and Linux lists
        assert_eq!(choose_on(Os::Mac, &["a/consola.ttf"], None), None);
        // nor Menlo of the Windows one
        assert_eq!(choose_on(Os::Windows, &["a/Menlo.ttc"], None), None);
    }

    #[test]
    fn linux_bold_files_are_used() {
        let c = choose_on(
            Os::Linux,
            &["a/DejaVuSansMono.ttf", "a/DejaVuSansMono-Bold.ttf"],
            None,
        )
        .unwrap();
        assert_eq!(c.bold, vec![in_dir("a/DejaVuSansMono-Bold.ttf")]);
    }

    /// Even D2Coding lacks some glyphs: the fallback is always named, and
    /// (being lazy) costs nothing until one is missing.
    #[test]
    fn the_os_hangul_fallback_is_always_attached_lazily() {
        for (os, main, fallbacks) in [
            (
                Os::Mac,
                "a/Menlo.ttc",
                ["b/AppleSDGothicNeo.ttc", "a/AppleGothic.ttf"],
            ),
            (
                Os::Mac,
                "a/D2Coding.ttf",
                ["b/AppleSDGothicNeo.ttc", "a/AppleGothic.ttf"],
            ),
            (
                Os::Linux,
                "a/D2Coding.ttf",
                ["b/NotoSansCJK-Regular.ttc", "a/NanumGothic.ttf"],
            ),
        ] {
            let c = choose_on(os, &[main, fallbacks[0], fallbacks[1]], None).unwrap();
            // never in the eager list: it would take part in the cell width
            assert_eq!(c.regular, vec![in_dir(main)]);
            assert_eq!(
                c.lazy,
                [in_dir(fallbacks[0]), in_dir(fallbacks[1])],
                "{os:?} {main}"
            );
            // the second choice when the first is not installed
            let c = choose_on(os, &[main, fallbacks[1]], None).unwrap();
            assert_eq!(c.lazy, [in_dir(fallbacks[1])], "{os:?} {main}");
            let c = choose_on(os, &[main], None).unwrap();
            assert!(c.lazy.is_empty());
        }
    }

    /// Windows: the whole order, pinned.
    #[test]
    fn the_windows_order_is_nerd_d2coding_consolas() {
        let all = [
            "C:/Windows/Fonts/D2KodingLigatureNerdFontMono-Regular.ttf",
            "C:/Windows/Fonts/D2Coding.ttf",
            "L/Fonts/D2Coding-Ver1.3.2-20180524-all.ttc",
            "L/Fonts/consola.ttf",
        ];
        for (from, winner) in [(0, 0), (1, 2), (3, 3)] {
            // D2Coding: the user's folder before the system's
            let c = choose(&all[from..], None).unwrap();
            assert_eq!(c.regular[0], p(all[winner]));
        }
    }

    #[test]
    fn the_env_font_wins_over_the_search_on_every_os() {
        assert_eq!(FONT_ENV, "HDIR_GUI_FONT");
        for (os, installed) in [
            (Os::Windows, "a/D2Coding.ttf"),
            (Os::Mac, "a/D2Coding.ttf"),
            (Os::Linux, "a/D2Coding.ttf"),
        ] {
            let c = choose_on(os, &[installed], Some("z/My.ttf")).unwrap();
            assert_eq!(c.regular, vec![p("z/My.ttf")], "{os:?}");
        }
        // it gets the Hangul fallback too
        let c = choose_on(Os::Mac, &["a/AppleSDGothicNeo.ttc"], Some("z/My.ttf")).unwrap();
        assert_eq!(c.lazy, vec![in_dir("a/AppleSDGothicNeo.ttc")]);
    }

    fn face(family: &str, weight: u16, italic: bool) -> Face {
        Face {
            family: family.to_string(),
            weight,
            italic,
        }
    }

    #[test]
    fn the_regular_face_is_picked() {
        assert_eq!(pick_face(&[]), 0);
        let faces = [
            face("Menlo", 700, false),
            face("Menlo", 400, true),
            face("Menlo", 400, false),
        ];
        assert_eq!(pick_face(&faces), 2);
        // no 400: the nearest upright weight
        let faces = [face("X", 100, false), face("X", 500, false)];
        assert_eq!(pick_face(&faces), 1);
        // equals: the first one (D2Coding stays face 0)
        let faces = [
            face("D2Coding", 400, false),
            face("D2Coding ligature", 400, false),
        ];
        assert_eq!(pick_face(&faces), 0);
    }

    #[test]
    fn a_cjk_collection_gives_its_korean_face() {
        let faces = [
            face("Noto Sans CJK JP", 400, false),
            face("Noto Sans CJK KR", 700, false),
            face("Noto Sans CJK KR", 400, false),
            face("Noto Sans Mono CJK KR", 400, false),
        ];
        assert_eq!(pick_face(&faces), 2);
        // a word, not two letters inside another
        let faces = [face("Kr", 400, false), face("Akron", 400, false)];
        assert_eq!(pick_face(&faces), 0);
    }

    #[test]
    fn the_not_found_message_lists_folders_and_names() {
        use crate::i18n::{Lang, with_lang};
        let dirs = [p("/Users/x/Library/Fonts"), p("/Library/Fonts")];
        for (lang, word) in [(Lang::Ko, "글꼴"), (Lang::En, "font")] {
            let msg = with_lang(lang, || not_found_message(Os::Mac, &dirs));
            for part in [
                word,
                "/Users/x/Library/Fonts",
                "/Library/Fonts",
                "D2Coding",
                "Menlo.ttc",
                "Monaco.ttf",
                FONT_ENV,
            ] {
                assert!(msg.contains(part), "{part}: {msg}");
            }
            assert!(!msg.contains("consola"), "{msg}");
        }
        let msg = not_found_message(Os::Windows, &[]);
        assert!(
            msg.contains("consola.ttf") && !msg.contains("Menlo"),
            "{msg}"
        );
        let msg = not_found_message(Os::Linux, &[]);
        assert!(msg.contains("DejaVuSansMono.ttf"), "{msg}");
    }

    #[test]
    fn a_name_matches_whatever_its_ascii_case() {
        let os = |names: &[&str]| names.iter().map(OsString::from).collect::<Vec<_>>();
        let listing = os(&["DEJAVUSANSMONO.TTF", "dejavusansmono.ttf", "맑은.ttf"]);
        assert_eq!(
            match_name("DejaVuSansMono.ttf", &listing),
            Some(&listing[0])
        );
        // the exact spelling first
        assert_eq!(
            match_name("dejavusansmono.ttf", &listing),
            Some(&listing[1])
        );
        assert_eq!(match_name("DejaVuSans.ttf", &listing), None);
    }

    #[test]
    fn the_linux_hangul_fallbacks_are_preferred_in_this_order() {
        let names = [
            "NotoSansCJK-Regular.ttc",
            "NotoSansCJK.ttc",
            "NotoSansCJK-VF.ttc",
            "NotoSansCJK-VF.otf.ttc",
            "NotoSansCJKkr-VF.otf",
            "NotoSansKR-VF.otf",
            "NotoSansCJKkr-Regular.otf",
            "NotoSansKR-Regular.otf",
            "NotoSansMonoCJK-Regular.ttc",
            "NotoSansMonoCJKkr-Regular.otf",
            "NanumGothicCoding.ttf",
            "NanumGothic.ttf",
        ];
        for i in 0..names.len() {
            let mut have: Vec<String> = names[i..].iter().map(|n| format!("a/{n}")).collect();
            have.push("a/DejaVuSansMono.ttf".to_string());
            let have: Vec<&str> = have.iter().map(String::as_str).collect();
            let c = choose_on(Os::Linux, &have, None).unwrap();
            assert_eq!(c.lazy[0], in_dir(have[0]), "{}", names[i]);
        }
    }

    /// What a run did: the choice, the loads in order and the warnings.
    type Traced = (
        Option<FontChoice<PathBuf>>,
        Vec<(PathBuf, Load)>,
        Vec<String>,
    );

    /// Choose in folders `a` and `b` among `have`, of which `broken` cannot be
    /// loaded.
    fn traced(os: Os, have: &[&str], broken: &[&str], custom: Option<&str>) -> Traced {
        let have: HashSet<PathBuf> = have.iter().map(|f| in_dir(f)).collect();
        let broken: HashSet<PathBuf> = broken.iter().map(|f| in_dir(f)).collect();
        let custom = custom.map(in_dir);
        let (mut loads, mut warnings) = (Vec::new(), Vec::new());
        let choice = choose_fonts(
            os,
            &[p("a"), p("b")],
            custom.as_deref(),
            &|d, n| Some(d.join(n)).filter(|p| have.contains(p)),
            &mut |path, how| {
                loads.push((path.to_path_buf(), how));
                if broken.contains(path) || !have.contains(path) {
                    Err("not a font".to_string())
                } else {
                    Ok(path.to_path_buf())
                }
            },
            &mut |w| warnings.push(w),
        );
        (choice, loads, warnings)
    }

    #[test]
    fn a_broken_font_is_passed_over_for_the_next_candidate() {
        // the same family in another folder, the same family under another
        // name, then another family
        for (have, winner) in [
            (vec!["a/D2Coding.ttf", "b/D2Coding.ttf"], "b/D2Coding.ttf"),
            (
                vec!["a/D2Coding.ttf", "a/D2Coding-Ver1.3.2-20180524.ttf"],
                "a/D2Coding-Ver1.3.2-20180524.ttf",
            ),
            (vec!["a/D2Coding.ttf", "a/Menlo.ttc"], "a/Menlo.ttc"),
        ] {
            let (c, _, warnings) = traced(Os::Mac, &have, &["a/D2Coding.ttf"], None);
            assert_eq!(c.unwrap().regular, vec![in_dir(winner)]);
            assert_eq!(warnings.len(), 1, "{warnings:?}");
            let name = in_dir("a/D2Coding.ttf").display().to_string();
            assert!(warnings[0].contains(&name), "{warnings:?}");
            assert!(warnings[0].contains("not a font"), "{warnings:?}");
        }
        let (c, _, warnings) = traced(Os::Mac, &["a/Menlo.ttc"], &["a/Menlo.ttc"], None);
        assert_eq!(c, None);
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn the_skip_and_refuse_notes_follow_the_language() {
        use crate::i18n::{Lang, with_lang};
        let have = ["a/My.ttf", "a/D2Coding.ttf", "a/Menlo.ttc"];
        for (lang, refused, skipped) in [
            (Lang::Ko, "설치된 글꼴을 씁니다", "건너뜁니다"),
            (Lang::En, "using the installed fonts", "skipped"),
        ] {
            let (_, _, warnings) =
                with_lang(lang, || traced(Os::Mac, &have, &have[..2], Some(have[0])));
            assert_eq!(warnings.len(), 2, "{warnings:?}");
            assert!(warnings[0].starts_with(FONT_ENV), "{warnings:?}");
            assert!(warnings[0].ends_with(refused), "{warnings:?}");
            assert!(warnings[1].ends_with(skipped), "{warnings:?}");
        }
    }

    #[test]
    fn a_broken_nerd_font_does_not_turn_the_icons_on() {
        let nerd = "a/D2KodingLigatureNerdFontMono-Regular.ttf";
        let (c, _, _) = traced(Os::Linux, &[nerd, "a/DejaVuSansMono.ttf"], &[nerd], None);
        assert!(!c.unwrap().nerd);
    }

    #[test]
    fn broken_bold_and_fallback_files_are_left_out() {
        let have = ["a/consola.ttf", "a/consolab.ttf", "a/malgun.ttf"];
        let (c, _, warnings) = traced(Os::Windows, &have, &have[1..], None);
        let c = c.unwrap();
        assert_eq!(c.regular, vec![in_dir("a/consola.ttf")]);
        assert!(c.bold.is_empty());
        assert!(c.lazy.is_empty());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }

    #[test]
    fn every_hangul_font_is_named_in_order_to_fall_back_on() {
        let have = [
            "a/DejaVuSansMono.ttf",
            "b/NotoSansCJK-Regular.ttc",
            "a/NanumGothic.ttf",
            "b/NanumGothic.ttf",
        ];
        let c = choose_on(Os::Linux, &have, None).unwrap();
        // by name first, then by folder
        assert_eq!(
            c.lazy,
            vec![
                in_dir("b/NotoSansCJK-Regular.ttc"),
                in_dir("a/NanumGothic.ttf"),
                in_dir("b/NanumGothic.ttf"),
            ]
        );
        // not the main font, nor a file that already failed
        let custom = "a/NanumGothic.ttf";
        let (c, _, _) = traced(Os::Linux, &have, &[], Some(custom));
        assert_eq!(
            c.unwrap().lazy,
            vec![
                in_dir("b/NotoSansCJK-Regular.ttc"),
                in_dir("b/NanumGothic.ttf")
            ]
        );
        let (c, _, _) = traced(Os::Linux, &have, &[custom], Some(custom));
        assert_eq!(c.unwrap().lazy.len(), 2);
        // Windows names Malgun Gothic alone, from the first folder that has it
        let have = ["a/D2Coding.ttf", "a/malgun.ttf", "b/malgun.ttf"];
        let c = choose_on(Os::Windows, &have, None).unwrap();
        assert_eq!(c.lazy, vec![in_dir("a/malgun.ttf")]);
    }

    #[test]
    fn a_folder_named_twice_names_its_fallback_once() {
        let c = run(
            Os::Linux,
            &[p("a"), p("a")],
            None,
            &files(&["a/DejaVuSansMono.ttf", "a/NanumGothic.ttf"]),
        )
        .unwrap();
        assert_eq!(c.lazy, vec![in_dir("a/NanumGothic.ttf")]);
    }

    #[test]
    fn the_lazy_fallback_is_named_but_not_loaded() {
        let have = ["a/Menlo.ttc", "a/AppleSDGothicNeo.ttc"];
        let (c, loads, _) = traced(Os::Mac, &have, &[], None);
        assert_eq!(c.unwrap().lazy, vec![in_dir(have[1])]);
        assert_eq!(loads, vec![(in_dir(have[0]), Load::Searched)]);
    }

    #[test]
    fn a_users_file_that_will_not_load_gives_way_to_the_search() {
        // not a font, and not there at all
        for have in [vec!["a/My.ttf", "a/Menlo.ttc"], vec!["a/Menlo.ttc"]] {
            let (c, loads, warnings) = traced(Os::Mac, &have, &["a/My.ttf"], Some("a/My.ttf"));
            assert_eq!(c.unwrap().regular, vec![in_dir("a/Menlo.ttc")]);
            assert_eq!(loads[0], (in_dir("a/My.ttf"), Load::AsIs));
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].starts_with(FONT_ENV), "{warnings:?}");
            assert!(warnings[0].contains("My.ttf"), "{warnings:?}");
        }
    }

    #[test]
    fn only_the_users_file_is_loaded_as_it_is() {
        for os in [Os::Windows, Os::Mac, Os::Linux] {
            let have = ["a/My.ttf", "a/D2Coding.ttf"];
            let (_, loads, _) = traced(os, &have, &[], Some("a/My.ttf"));
            assert_eq!(loads, vec![(in_dir(have[0]), Load::AsIs)], "{os:?}");
        }
    }

    #[test]
    fn no_file_is_loaded_twice() {
        // the user's file is also an installed candidate, and it is broken
        let d2 = "a/D2Coding.ttf";
        let (_, loads, warnings) = traced(Os::Mac, &[d2, "a/Menlo.ttc"], &[d2], Some(d2));
        assert_eq!(loads.len(), 2, "{loads:?}");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        // the user's file is also the fallback: it is not needed again
        for (os, file) in [
            (Os::Mac, "a/AppleGothic.ttf"),
            (Os::Windows, "a/malgun.ttf"),
        ] {
            let (c, loads, _) = traced(os, &[file], &[], Some(file));
            let c = c.unwrap();
            assert_eq!((c.regular.len(), c.lazy.len()), (1, 0), "{os:?}");
            assert_eq!(loads.len(), 1, "{os:?}");
        }
    }

    #[test]
    fn a_relative_home_is_not_used() {
        for home in ["", "me", "./me"] {
            let home = Some(Path::new(home));
            for os in [Os::Mac, Os::Linux] {
                assert_eq!(
                    font_dirs(os, &|_| None, home),
                    font_dirs(os, &|_| None, None),
                    "{os:?} {home:?}"
                );
            }
        }
    }
}
