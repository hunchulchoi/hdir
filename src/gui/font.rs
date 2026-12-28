//! Which installed fonts the GUI falls back to, and where they are. Pure: the
//! caller finds and loads them. The main font is part of the program (see
//! [`super::fontset::load_main`]).

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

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

/// Fonts of the OS with what the main font lacks, best first. That one has
/// Hangul, kana and the Hanja of Korean and Japanese text: what is missing in
/// file names is mostly simplified Chinese (which the Korean fonts of the OS,
/// Malgun Gothic and Apple SD Gothic Neo, do not have either).
fn fallback_fonts(os: Os) -> &'static [&'static str] {
    match os {
        Os::Windows => &["msyh.ttc", "simsun.ttc"],
        Os::Mac => &[
            "Hiragino Sans GB.ttc",
            "STHeiti Light.ttc",
            "Arial Unicode.ttf",
        ],
        // Regular files and collections, then variable ones (drawn at
        // weight 400), then other families
        Os::Linux => &[
            "NotoSansCJK-Regular.ttc",
            "NotoSansCJK.ttc",
            "NotoSansCJK-VF.ttc",
            "NotoSansCJK-VF.otf.ttc",
            "NotoSansCJKkr-VF.otf",
            "NotoSansCJKkr-Regular.otf",
            "NotoSansMonoCJK-Regular.ttc",
            "NotoSansMonoCJKkr-Regular.otf",
            "DroidSansFallbackFull.ttf",
            "wqy-microhei.ttc",
            "wqy-zenhei.ttc",
        ],
    }
}

/// Where the installed font `name` of folder `dir` is, if there is one.
pub type Find<'a> = &'a dyn Fn(&Path, &str) -> Option<PathBuf>;

/// The installed fonts to read, the first fit one of them, when a character is
/// missing from the main font; best first, none twice. `dirs` are the folders
/// to look in, in order of preference (see [`font_dirs`]), and `find` looks up
/// an installed font.
pub fn fallback_files(os: Os, dirs: &[PathBuf], find: Find) -> Vec<PathBuf> {
    // a folder may be listed twice
    let mut seen = HashSet::new();
    fallback_fonts(os)
        .iter()
        .flat_map(|name| dirs.iter().filter_map(move |dir| find(dir, name)))
        .filter(|file| seen.insert(file.clone()))
        .collect()
}

/// Env var naming a font file to use before the one in the program.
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

    /// The fallbacks among files in the folders `a` (preferred) and `b`.
    fn fallbacks(os: Os, have: &[&str]) -> Vec<PathBuf> {
        let have: HashSet<PathBuf> = have.iter().map(|f| in_dir(f)).collect();
        fallback_files(os, &[p("a"), p("b"), p("a")], &|d, n| {
            Some(d.join(n)).filter(|p| have.contains(p))
        })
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

    /// `"a/x.ttf"` the way the chooser joins it.
    fn in_dir(file: &str) -> PathBuf {
        let (dir, name) = file.split_once('/').unwrap();
        p(dir).join(name)
    }

    #[test]
    fn the_name_comes_before_the_folder_and_no_file_is_named_twice() {
        for (os, first, second) in [
            (Os::Mac, "Hiragino Sans GB.ttc", "STHeiti Light.ttc"),
            (Os::Linux, "NotoSansCJK-Regular.ttc", "wqy-zenhei.ttc"),
            (Os::Windows, "msyh.ttc", "simsun.ttc"),
        ] {
            let (first, second) = (format!("b/{first}"), format!("a/{second}"));
            assert_eq!(
                fallbacks(os, &[&second, &first]),
                [in_dir(&first), in_dir(&second)],
                "{os:?}"
            );
            assert_eq!(fallbacks(os, &[&second]), [in_dir(&second)], "{os:?}");
            assert!(fallbacks(os, &[]).is_empty());
        }
    }

    #[test]
    fn each_system_has_its_own_fallbacks() {
        for (os, file) in [
            (Os::Windows, "a/msyh.ttc"),
            (Os::Mac, "a/Hiragino Sans GB.ttc"),
            (Os::Linux, "a/NotoSansCJK-Regular.ttc"),
        ] {
            for other in [Os::Windows, Os::Mac, Os::Linux] {
                let found = fallbacks(other, &[file]);
                assert_eq!(found.len(), usize::from(other == os), "{other:?} {file}");
            }
        }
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
    fn the_linux_fallbacks_are_preferred_in_this_order() {
        let names = [
            "NotoSansCJK-Regular.ttc",
            "NotoSansCJK.ttc",
            "NotoSansCJK-VF.ttc",
            "NotoSansCJK-VF.otf.ttc",
            "NotoSansCJKkr-VF.otf",
            "NotoSansCJKkr-Regular.otf",
            "NotoSansMonoCJK-Regular.ttc",
            "NotoSansMonoCJKkr-Regular.otf",
            "DroidSansFallbackFull.ttf",
            "wqy-microhei.ttc",
            "wqy-zenhei.ttc",
        ];
        for i in 0..names.len() {
            let have: Vec<String> = names[i..].iter().map(|n| format!("a/{n}")).collect();
            let have: Vec<&str> = have.iter().map(String::as_str).collect();
            assert_eq!(fallbacks(Os::Linux, &have)[0], in_dir(have[0]));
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
