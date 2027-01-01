//! `examples/plugins/s3` with an `aws` of the test's own: it writes down how it
//! was called and gives back what the real one printed. No other one can be
//! reached, and no bucket.

use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use super::super::output::{self, Listing};
use super::{example, manifest};
use crate::testutil::write_script;

/// Its words, one a line, and an empty line. What it prints is in a file each:
/// `answer` for the first name that begins with a text, `odd` for the names that
/// lead out of a folder, `size` for that of an object, `list` for the rest. It
/// gives no part of an object. With a file `makes` it makes what is copied here,
/// in the folder of the test only; with a file `fails` a copy fails after that.
const AWS: &str = r#"#!/bin/sh
printf '%s\n' "$@" '' >> "$FAKE/log"
case "$*" in
*"'/../'"*) exec /bin/cat "$FAKE/odd" ;;
*--max-keys=1\ *) exec /bin/cat "$FAKE/answer" ;;
*head-object*) exec /bin/cat "$FAKE/size" ;;
*--range=*) printf '\nno part\n' >&2; exit 254 ;;
*\ s3\ cp\ *)
  for to; do :; done
  [ -e "$FAKE/makes" ] || to=s3://
  case $to in
  s3://*) ;;
  *..*) exit 9 ;;
  "$FAKE"/panel/*/) /bin/mkdir "$to" && echo x > "${to}x" ;;
  "$FAKE"/panel/*) echo x > "$to" ;;
  *) exit 9 ;;
  esac
  [ ! -e "$FAKE/fails" ] || exit 7 ;;
*) exec /bin/cat "$FAKE/list" ;;
esac
"#;

struct Sandbox {
    tmp: tempfile::TempDir,
    plugin: PathBuf,
}

fn sandbox() -> Sandbox {
    let tmp = tempfile::tempdir().unwrap();
    let plugin = tmp.path().join("s3 한글");
    let bin = tmp.path().join("bin");
    let panel = tmp.path().join("panel");
    for dir in [&plugin, &bin, &panel, &tmp.path().join(".aws")] {
        fs::create_dir(dir).unwrap();
    }
    let text = fs::read_to_string(example("s3").join("s3.sh")).unwrap();
    assert!(!text.contains("/aws "), "by PATH only");
    // (the folders it adds to the PATH may hold a real one)
    let kept = text.replace("PATH=$PATH:/opt/homebrew/bin:/usr/local/bin\n", "");
    assert_ne!(kept, text);
    write_script(&plugin.join("s3.sh"), &kept);
    write_script(&bin.join("aws"), AWS);
    for tool in ["awk", "sed"] {
        let real = format!("#!/bin/sh\nexec /usr/bin/{tool} \"$@\"\n");
        write_script(&bin.join(tool), &real);
    }
    let prints = [
        ("list", ""),
        ("answer", ".\n"),
        ("odd", "0\n0\n"),
        ("size", "9\n"),
    ];
    for (file, text) in prints {
        fs::write(tmp.path().join(file), text).unwrap();
    }
    Sandbox { tmp, plugin }
}

impl Sandbox {
    fn run<S: AsRef<OsStr>>(&self, args: &[S]) -> Output {
        let bin = self.tmp.path().join("bin");
        assert!(bin.join("aws").is_file(), "no stand-in, nothing runs");
        Command::new(self.plugin.join("s3.sh"))
            .args(args)
            .current_dir(&self.plugin)
            .env_clear()
            .env("PATH", &bin)
            .env("HOME", self.tmp.path())
            .env("FAKE", self.tmp.path())
            .envs(
                self.journal()
                    .is_file()
                    .then(|| ("HDIR_JOURNAL", self.journal())),
            )
            .output()
            .unwrap()
    }

    /// What hdir gives an action to tell its journal in, once a test made it.
    fn journal(&self) -> PathBuf {
        self.tmp.path().join("journal")
    }

    /// What `args` told.
    fn tells<S: AsRef<OsStr>>(&self, args: &[S]) -> (Output, String) {
        fs::write(self.journal(), "").unwrap();
        let out = self.run(args);
        (out, fs::read_to_string(self.journal()).unwrap())
    }

    /// The answer to a listing: a JSON text a line, as aws writes them.
    fn lists(&self, lines: &[&str]) {
        let lines: Vec<String> = lines.iter().map(|l| format!("    \"{l}\"")).collect();
        self.prints("list", &format!("[\n{}\n]\n", lines.join(",\n")));
    }

    fn prints(&self, file: &str, text: &str) {
        fs::write(self.tmp.path().join(file), text).unwrap();
    }

    fn list(&self, at: &str) -> Listing {
        let out = self.run(&["list", "--", at]);
        assert!(out.status.success(), "{out:?}");
        output::parse(&out.stdout, false, manifest::Format::Json).unwrap()
    }

    /// The words of each call.
    fn calls(&self) -> Vec<Vec<String>> {
        let log = fs::read_to_string(self.tmp.path().join("log")).unwrap_or_default();
        let calls = log.split("\n\n").filter(|c| !c.is_empty());
        calls
            .map(|c| c.lines().map(String::from).collect())
            .collect()
    }
}

fn ids(listing: &Listing) -> Vec<&str> {
    listing.rows.iter().map(|r| r.id.as_str()).collect()
}

fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn the_top_shows_the_profiles_and_ones_own_places_and_no_key() {
    let b = sandbox();
    let aws = b.tmp.path().join(".aws");
    let config = "[default]\nregion = x\n[profile work]\n [ profile \"my own\" ] \n\
        [profile not one]\n[sso-session corp]\n[services s]\ns3 =\n  endpoint_url = http://x\n";
    fs::write(aws.join("config"), config).unwrap();
    let keys = "[work]\naws_secret_access_key = TOPSECRET\n[only here]\r\n[a/b]\n";
    fs::write(aws.join("credentials"), keys).unwrap();
    fs::write(
        b.plugin.join("places"),
        "# mine\n\nwork/logs/2026\nwork/logs/\n",
    )
    .unwrap();
    let out = b.run(&["list", "--", ""]);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("TOPSECRET"));
    assert_eq!(
        ids(&b.list("")),
        [
            "work/logs/2026/",
            "work/logs/",
            "default/",
            "work/",
            "my own/",
            "only here/"
        ]
    );
    assert!(b.calls().is_empty(), "read without aws");
}

#[test]
fn with_no_profile_the_variables_are_a_place() {
    let b = sandbox();
    let top = b.list("");
    assert_eq!(ids(&top), ["(env)/"]);
    assert!(top.note.unwrap().contains("aws configure"));
    b.list("(env)/");
    assert!(!b.calls()[0].contains(&"--profile".to_string()));
}

#[test]
fn a_folder_shows_every_name_as_it_is() {
    let b = sandbox();
    // as printed by aws 2, for a server that writes the names as in addresses
    let time = "2026-12-28T21:17:17+00:00";
    b.lists(&[
        "H url a+b/",
        "F a+b/%ED%95%9C%EA%B8%80+x/",
        &format!("K 0 {time} a+b/"),
        &format!("K 1536 {time} a+b/plus%2Bone%25.txt"),
        &format!("K 5 {time} a+b/q%22%5Cn%27"),
        &format!("K 5 {time} a+b/%24%28id%29"),
        &format!("K 5 {time} a+b/one%0Atwo"),
        &format!("K 5 {time} a+b/t%09ab"),
        &format!("K 5 {time} a+b/%F0%9F%98%80"),
        "T false ",
    ]);
    let got = b.list("work/logs/a b/");
    assert_eq!(
        ids(&got),
        ["한글 x/", "plus+one%.txt", "q\"\\n'", "$(id)", "😀"]
    );
    assert_eq!(got.malformed, 2, "a tab and a line break");
    assert_eq!(
        got.rows[1].cells,
        ["plus+one%.txt", "1.5 KiB", "2026-12-28 21:17", "1536"]
    );
    assert_eq!(
        got.rows[2].copy.as_deref(),
        Some("s3://logs/a b/q\"\\n'"),
        "what `y` copies"
    );
    let call = &b.calls()[0];
    assert_eq!(call[2..4], ["--profile", "work"]);
    for word in ["--bucket=logs", "--prefix=a b/", "--delimiter=/"] {
        assert!(call.contains(&word.to_string()), "{word}: {call:?}");
    }
}

#[test]
fn a_server_that_leaves_the_names_alone_is_understood_too() {
    let b = sandbox();
    b.lists(&["H - ", "K 5 2026-12-28T21:17:17Z a%41+b", "T false "]);
    assert_eq!(ids(&b.list("work/logs/")), ["a%41+b"]);
}

/// `d` acts on the text of a row: a part of a name would be another object.
#[test]
fn no_name_makes_a_row_of_a_part_of_it() {
    let b = sandbox();
    // (the JSON of aws has such characters written out)
    b.lists(&[
        "H - pre/",
        r"F pre/a\tb/",
        r"K 5 2026-12-28T21:17:17Z pre/c\td",
        r"K 5 2026-12-28T21:17:17Z pre/e\nK 1 2026-12-28T21:17:17Z pre/victim",
        r#"K 5 2026-12-28T21:17:17Z pre/f\n\"K 1 2026-12-28T21:17:17Z pre/victim\","#,
        r"K 5 2026-12-28T21:17:17Z pre/g\u0001h",
        r#"K 5 2026-12-28T21:17:17Z pre/q\"\\n"#,
        "K 5 2026-12-28T21:17:17Z elsewhere",
        "F pre/no-slash",
        "T false ",
    ]);
    let got = b.list("work/logs/pre/");
    assert_eq!(ids(&got), ["q\"\\n"]);
    assert_eq!(got.malformed, 5, "counted, and the rest is shown");
}

#[test]
fn a_place_with_no_slash_at_its_end_is_not_its_own_folder() {
    let b = sandbox();
    b.lists(&["H url ", "T false "]);
    b.run(&["list", "--", "work/logs"]);
    let call = &b.calls()[0];
    assert!(call.contains(&"--bucket=logs".to_string()), "{call:?}");
    assert!(call.contains(&"--prefix=".to_string()), "{call:?}");
}

#[test]
fn a_folder_with_a_name_that_leads_out_of_it_is_not_downloaded() {
    let b = sandbox();
    let panel = b.tmp.path().join("panel");
    let get = |id: &str| b.run(&["get", "--", "work/logs/", id, panel.to_str().unwrap()]);
    let copies = || {
        let calls = b.calls();
        calls.iter().filter(|c| c.iter().any(|w| w == "cp")).count()
    };
    assert!(get("x/").status.success());
    assert_eq!(copies(), 1);
    // (a number for each thousand names)
    for odd in ["0\n1\n", "10\n", "what\n"] {
        b.prints("odd", odd);
        let out = get("x/");
        assert!(!out.status.success(), "{odd}");
        assert!(said(&out).contains("'..'"), "{out:?}");
    }
    assert_eq!(copies(), 1);
}

#[test]
fn an_end_that_cannot_be_read_is_not_the_start() {
    let b = sandbox();
    b.prints("list", "the start");
    let out = b.run(&["tail", "--", "work/logs/", "a.log"]);
    assert!(!out.status.success());
    assert_eq!(said(&out).trim(), "no part");
    assert!(out.stdout.is_empty(), "{out:?}");
    // no part fits an empty one
    b.prints("size", "0\n");
    let out = b.run(&["tail", "--", "work/logs/", "a.log"]);
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
}

#[test]
fn a_server_that_stops_in_the_middle_is_told_of() {
    let b = sandbox();
    b.lists(&["H url ", "K 5 2026-12-28T21:17:17Z x", "T true "]);
    let got = b.list("work/logs/");
    assert_eq!(ids(&got), ["x"]);
    assert!(got.note.unwrap().contains("does not go on"));
}

#[test]
fn only_looking_around_gives_up_soon() {
    let b = sandbox();
    let tries =
        "#!/bin/sh\nprintf '%s\\n' \"${AWS_MAX_ATTEMPTS-as aws has it}\" >> \"$FAKE/tries\"\n";
    write_script(&b.tmp.path().join("bin").join("aws"), tries);
    let panel = b.tmp.path().join("panel");
    b.run(&["info", "--", "work/logs/", "a"]);
    b.run(&["get", "--", "work/logs/", "a", panel.to_str().unwrap()]);
    let tried = fs::read_to_string(b.tmp.path().join("tries")).unwrap();
    assert_eq!(tried, "2\nas aws has it\n");
}

#[test]
fn a_very_large_folder_ends_after_five_pages() {
    let b = sandbox();
    let line = r#"T true a\"b\\=="#;
    b.lists(&["H url ", "K 5 2026-12-28T21:17:17Z x", line]);
    let got = b.list("work/logs/");
    assert_eq!(got.rows.len(), 5);
    assert!(got.note.unwrap().contains("5,000"));
    let calls = b.calls();
    assert_eq!(calls.len(), 5);
    let on = r#"--continuation-token=a"b\=="#.to_string();
    assert!(!calls[0].contains(&on) && calls[1].contains(&on));
}

#[test]
fn an_action_on_what_is_no_object_reaches_no_aws() {
    let b = sandbox();
    let panel = b.tmp.path().join("panel");
    let panel = panel.to_str().unwrap();
    let odd: [&[&str]; 14] = [
        &["view", "--", "work/logs/", "folder/"],
        &["view", "--", "work/", "logs"],
        &["view", "--", "work/logs/", "file:///etc/hosts"],
        &["tail", "--", "work/logs/fileb:/", "/etc/hosts"],
        &["delete", "--", "work/logs/", "folder/"],
        &["delete", "--", "work/", "logs/"],
        &["delete", "--", "", "work/"],
        &["info", "--", "work/a;b/", "x"],
        &["get", "--", "work/logs/", "..", panel],
        &["get", "--", "work/logs/x/", "../", panel],
        &["get", "--", "work/logs/", "/", panel],
        &["get", "--", "work/", "logs/", panel],
        &["put", "--", "work/", panel],
        &["wipe", "--", "work/logs/", "x"],
    ];
    for args in odd {
        let out = b.run(args);
        assert!(!out.status.success(), "{args:?}");
        assert!(!said(&out).is_empty(), "{args:?}: it says why");
    }
    assert_eq!(b.calls(), Vec::<Vec<String>>::new());
}

#[test]
fn what_is_in_the_panels_folder_is_not_written_over() {
    let b = sandbox();
    let panel = b.tmp.path().join("panel");
    fs::write(panel.join("a.txt"), "mine").unwrap();
    std::os::unix::fs::symlink("nowhere", panel.join("link")).unwrap();
    let dir = panel.to_str().unwrap();
    for id in ["a.txt", "a.txt/", "link"] {
        let out = b.run(&["get", "--", "work/logs/", id, dir]);
        assert!(!out.status.success(), "{id}");
        assert!(said(&out).contains("already"), "{id}");
    }
    assert!(b.calls().is_empty());
    let out = b.run(&["get", "--", "work/logs/x/", "-b 한글.txt", dir]);
    assert!(out.status.success(), "{out:?}");
    let to = format!("{dir}/-b 한글.txt");
    let call = &b.calls()[0];
    assert_eq!(call[call.len() - 2..], ["s3://logs/x/-b 한글.txt", &to]);
}

#[test]
fn what_is_in_the_bucket_is_not_written_over() {
    let b = sandbox();
    let panel = b.tmp.path().join("panel");
    fs::create_dir(panel.join("묶음")).unwrap();
    fs::write(panel.join("-a b.txt"), "x").unwrap();
    let (dir, file) = (panel.join("묶음"), panel.join("-a b.txt"));
    let put = |files: &[&PathBuf]| {
        let mut args = vec!["put".into(), "--".into(), "work/logs/x/".into()];
        args.extend(files.iter().map(|f| f.as_os_str().to_os_string()));
        b.run(&args)
    };
    let copies = || {
        let calls = b.calls();
        calls.iter().filter(|c| c.iter().any(|w| w == "cp")).count()
    };
    // a longer name that begins the same is another one
    b.prints("answer", "x/-a b.txt2.\n");
    assert!(put(&[&file]).status.success());
    assert_eq!(copies(), 1);
    for (answer, file) in [("x/-a b.txt.\n", &file), ("x/묶음/any.\n", &dir)] {
        b.prints("answer", answer);
        let out = put(&[file]);
        assert!(!out.status.success());
        assert!(said(&out).contains("already"), "{out:?}");
    }
    // nothing goes up when one of them cannot
    let gone = panel.join("gone");
    let link = panel.join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    b.prints("answer", ".\n");
    assert!(!put(&[&file, &gone]).status.success());
    let out = put(&[&file, &link]);
    assert!(!out.status.success() && said(&out).contains("link"));
    assert_eq!(copies(), 1);
    assert!(put(&[&file, &dir]).status.success());
    let calls = b.calls();
    let last = calls.last().unwrap();
    assert_eq!(last.last().unwrap(), "s3://logs/x/묶음/");
    assert!(last.contains(&"--no-follow-symlinks".to_string()));
    // a name that ends with a line break is compared with it
    let end = panel.join("end\n");
    fs::write(&end, "x").unwrap();
    b.prints("answer", "x/end\n.\n");
    assert!(said(&put(&[&end])).contains("already"));
}

#[test]
fn what_was_downloaded_is_told_to_the_journal() {
    let b = sandbox();
    let panel = b.tmp.path().join("panel");
    let dir = panel.to_str().unwrap();
    b.prints("makes", "");
    let get = |id: &str| b.tells(&["get", "--", "work/logs/x/", id, dir]);
    let (out, told) = get("-b 한글.txt");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(told, format!("made\t{dir}/-b 한글.txt\n"));
    assert_eq!(get("묶음/").1, format!("made\t{dir}/묶음\n"));
    // what was there is not written over, and not told
    assert_eq!(get("-b 한글.txt").1, "");
    // a name of two lines would be two lines
    let (out, told) = get("a\nmade\t/etc/x");
    assert!(!out.status.success() && told.is_empty(), "{told}");
    // (hdir takes a carriage return before the line's end for a part of it)
    for id in ["a\nmade\tb", "a\n", "a\r"] {
        let (out, told) = get(id);
        assert!(out.status.success() && told.is_empty(), "{id:?}: {told}");
    }
    // a folder that came in part is there, too
    b.prints("fails", "");
    let (out, told) = get("part/");
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(told, format!("made\t{dir}/part\n"));
}

#[test]
fn what_was_done_in_the_bucket_is_told_to_the_journal() {
    let b = sandbox();
    let panel = b.tmp.path().join("panel");
    fs::create_dir(panel.join("묶음")).unwrap();
    fs::write(panel.join("-a b.txt"), "x").unwrap();
    let files = ["-a b.txt", "묶음"].map(|n| panel.join(n).to_str().unwrap().to_string());
    let mut args = ["put", "--", "work/logs/x/"].map(String::from).to_vec();
    args.extend(files);
    let (out, told) = b.tells(&args);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        told,
        "did\tuploaded: s3://logs/x/-a b.txt\ndid\tuploaded: s3://logs/x/묶음/\n"
    );
    let delete = |id: &str| b.tells(&["delete", "--", "work/logs/x/", id]).1;
    assert_eq!(delete("a.txt"), "did\tdeleted: s3://logs/x/a.txt\n");
    for id in ["a\nmade\t/etc/x", "a\n", "a\r"] {
        assert_eq!(delete(id), "did\tdeleted: s3://logs/x/a…\n", "{id:?}");
    }
    // what failed was not done
    b.prints("fails", "");
    let (out, told) = b.tells(&args);
    assert!(!out.status.success() && told.is_empty(), "{told}");
    // what only reads tells nothing
    fs::remove_file(b.tmp.path().join("fails")).unwrap();
    b.prints("size", "0\n");
    for verb in ["view", "tail", "info"] {
        let (out, told) = b.tells(&[verb, "--", "work/logs/x/", "a.txt"]);
        assert!(out.status.success() && told.is_empty(), "{verb}: {out:?}");
    }
}
