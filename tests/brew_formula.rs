//! HDIR-532: `scripts/brew-formula.py` writes the version and the bottles of a
//! release into a formula of the tap. It touches files of the test only.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const SUM: &str = "9091b3c853be4b14085b9c0f40713e010f8bc7f15c9a710d5c7a1ee47bd0fe86";
const URL: &str = "https://github.com/hunchulchoi/hdir/archive/refs/tags/v1.2.3.tar.gz";

const FORMULA: &str = r##"class Hdir < Formula
  desc "Mdir-style dual-panel TUI file manager"
  homepage "https://github.com/hunchulchoi/hdir"
  url "https://github.com/hunchulchoi/hdir/archive/refs/tags/v1.2.2.tar.gz"
  sha256 "1111111111111111111111111111111111111111111111111111111111111111"
  license "MIT"

  depends_on "rust" => :build

  def install
    system "cargo", "install", *std_cargo_args
  end

  test do
    assert_equal "hdir #{version}", shell_output("#{bin}/hdir --version").strip
  end
end
"##;

struct Files {
    dir: tempfile::TempDir,
}

/// The computers of the release have Python; a bare Linux may not.
fn no_python() -> bool {
    let none = Command::new("python3").arg("--version").output().is_err();
    assert!(!none || std::env::var_os("GITHUB_ACTIONS").is_none());
    if none {
        eprintln!("skipped: no python3");
    }
    none
}

impl Files {
    fn new(formula: &str) -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        fs::write(dir.path().join("hdir.rb"), formula).unwrap();
        Files { dir }
    }

    fn formula(&self) -> PathBuf {
        self.dir.path().join("hdir.rb")
    }

    fn text(&self) -> String {
        fs::read_to_string(self.formula()).unwrap()
    }

    /// What `brew bottle --json` writes, as far as it is read.
    fn json(&self, name: &str, tag: &str, cellar: &str, sum: &str) -> PathBuf {
        let p = self
            .dir
            .path()
            .join(format!("{name}--1.2.3.{tag}.bottle.json"));
        let text = format!(
            r#"{{"hunchulchoi/tap/{name}": {{"formula": {{"name": "{name}", "pkg_version": "1.2.3"}},
            "bottle": {{"root_url": "https://github.com/hunchulchoi/hdir/releases/download/v1.2.3",
            "cellar": "{cellar}", "rebuild": 0, "tags": {{"{tag}": {{"filename": "{name}-1.2.3.{tag}.bottle.tar.gz",
            "local_filename": "{name}--1.2.3.{tag}.bottle.tar.gz", "cellar": "{cellar}", "sha256": "{sum}"}}}}}}}}}}"#
        );
        fs::write(&p, text).unwrap();
        p
    }

    fn run(&self, version: &str, url: &str, sum: &str, jsons: &[&Path]) -> Output {
        Command::new("python3")
            .arg("-I")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/brew-formula.py"))
            .arg(self.formula())
            .args([version, url, sum])
            .args(jsons)
            .output()
            .unwrap()
    }

    fn write(&self, jsons: &[&Path]) {
        let out = self.run("1.2.3", URL, SUM, jsons);
        assert!(out.status.success(), "{out:?}");
    }

    /// The run fails, says `why`, and leaves the formula as it was.
    fn refuses(&self, out: &Output, why: &str) {
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && said.contains(why), "{out:?}");
    }
}

#[test]
fn a_new_version_without_bottles_changes_two_lines() {
    if no_python() {
        return;
    }
    let f = Files::new(FORMULA);
    f.write(&[]);
    let want = FORMULA
        .replace("v1.2.2", "v1.2.3")
        .replace(&"1".repeat(64), SUM);
    assert_eq!(f.text(), want);
}

#[test]
fn bottles_are_written_after_the_license() {
    if no_python() {
        return;
    }
    let f = Files::new(FORMULA);
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let arm = f.json("hdir", "arm64_sequoia", "any_skip_relocation", &a);
    let intel = f.json("hdir", "sequoia", "/usr/local/Cellar", &b);
    f.write(&[&intel, &arm]);
    let block = format!(
        "  license \"MIT\"\n\n  bottle do\n    \
         root_url \"https://github.com/hunchulchoi/hdir/releases/download/v1.2.3\"\n    \
         sha256 cellar: :any_skip_relocation, arm64_sequoia: \"{a}\"\n    \
         sha256 cellar: \"/usr/local/Cellar\",  sequoia:       \"{b}\"\n  end\n\n  depends_on"
    );
    assert!(f.text().contains(&block), "{}", f.text());
}

/// The bottles of the version before are not left for the new one.
#[test]
fn old_bottles_and_a_revision_go() {
    if no_python() {
        return;
    }
    let f =
        Files::new(&FORMULA.replace("  license \"MIT\"\n", "  license \"MIT\"\n  revision 2\n"));
    let arm = f.json("hdir", "arm64_sequoia", "any", &"a".repeat(64));
    f.write(&[&arm]);
    assert!(f.text().contains("bottle do") && f.text().contains("cellar: :any, "));
    // the same again gives the same file
    let once = f.text();
    f.write(&[&arm]);
    assert_eq!(f.text(), once);
    f.write(&[]);
    let want = FORMULA
        .replace("v1.2.2", "v1.2.3")
        .replace(&"1".repeat(64), SUM);
    assert_eq!(f.text(), want);
}

#[test]
fn what_does_not_belong_together_is_refused() {
    if no_python() {
        return;
    }
    let f = Files::new(FORMULA);
    let sum = "a".repeat(64);
    let gui = f.json("hdir-gui", "arm64_sequoia", "any", &sum);
    f.refuses(&f.run("1.2.3", URL, SUM, &[&gui]), "hdir-gui");
    let arm = f.json("hdir", "arm64_sequoia", "any", &sum);
    f.refuses(&f.run("1.2.4", URL, SUM, &[&arm]), "1.2.4");
    f.refuses(&f.run("1.2.3", URL, SUM, &[&arm, &arm]), "twice");
    f.refuses(&f.run("1.2.3", URL, "abc", &[]), "sha256");
    f.refuses(&f.run("1.2", URL, SUM, &[]), "version");
    f.refuses(&f.run("1.2.4", URL, SUM, &[]), "url");
    f.refuses(&f.run("1.2.3", "https://x/\"; system \"x", SUM, &[]), "url");
    let odd = f.json("hdir", "arm64_sequoia", "x\\\"; system \\\"x", &sum);
    f.refuses(&f.run("1.2.3", URL, SUM, &[&odd]), "cellar");
    assert_eq!(f.text(), FORMULA, "nothing was written");
    // a formula of another shape: no line, two of them, or more in the line
    for other in [
        FORMULA.replace("v1.2.2.tar.gz\"", "v1.2.2.tar.gz\", using: :curl"),
        FORMULA.replace("  license", "  sha256 \"2\"\n  license"),
        FORMULA.replace("  sha256 ", "  sha512 "),
        FORMULA.replace("  license \"MIT\"\n", ""),
        FORMULA.replace(
            "license \"MIT\"\n",
            "license all_of: [\n    \"MIT\",\n  ]\n",
        ),
    ] {
        let f = Files::new(&other);
        f.refuses(&f.run("1.2.3", URL, SUM, &[]), "hdir.rb");
        assert_eq!(f.text(), other);
    }
}

/// It is not taken away together with what follows it.
#[test]
fn a_block_of_another_shape_is_refused() {
    if no_python() {
        return;
    }
    let odd = FORMULA.replace(
        "  license \"MIT\"\n",
        "  license \"MIT\"\n\n  bottle do\n    root_url \"x\"\nend\n",
    );
    let f = Files::new(&odd);
    f.refuses(&f.run("1.2.3", URL, SUM, &[]), "bottle");
    assert_eq!(f.text(), odd);
}
