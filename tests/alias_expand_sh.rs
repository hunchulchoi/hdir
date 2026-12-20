//! Accepted alias templates run by a real `sh`: the program gets exactly the
//! name, whatever it holds. Skipped where there is no `sh`.

use hdir::aliases::{ExpandContext, Quote, Slot, expand_template};
use std::process::Command;

const HOSTILE: &[&str] = &[
    "$(echo PWNED)",
    "a; echo PWNED #",
    "x' ; echo PWNED ; '",
    "`echo PWNED`",
    "x\u{2019} ; echo PWNED ; \u{2019}",
    "\"; echo PWNED; \"",
    "-rf",
    "한글 파일",
    "path[$(echo PWNED)]",
    "host:file",
    "+!echo PWNED",
];

fn have_sh() -> bool {
    Command::new("sh")
        .args(["-c", "exit 0"])
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn accepted_templates_hand_sh_exactly_the_name_whatever_it_holds() {
    if !have_sh() {
        eprintln!("skipped: no sh");
        return;
    }
    let t = |s: &str| Slot::Text(s.to_string());
    for quote in [Quote::Sh, Quote::Fish] {
        // fish is only checked for the text it makes; sh runs it
        for name in HOSTILE {
            let ctx = ExpandContext {
                file: t(name),
                selected: vec![t(name), t("second one")],
                dir: t("/tmp/w d"),
                other: t("/tmp/other"),
                name: t(name),
                quote,
            };
            let lead = if name.starts_with(['-', '+']) || name.contains(':') {
                "./"
            } else {
                ""
            };
            for (tpl, want) in [
                ("echo {file}", vec![format!("[{lead}{name}]")]),
                (
                    "echo {name}.bak {dir}",
                    vec![format!("[{lead}{name}.bak]"), "[/tmp/w d]".into()],
                ),
                (
                    "echo {sel}",
                    vec![format!("[{lead}{name}]"), "[second one]".into()],
                ),
            ] {
                let line = expand_template(tpl, &ctx).unwrap();
                if quote == Quote::Fish {
                    continue;
                }
                let code = format!(
                    "echo() {{ for a in \"$@\"; do printf '[%s]\\n' \"$a\"; done; }}; {line}"
                );
                for sh in ["sh", "bash", "zsh", "ksh"] {
                    // on Windows `bash` may be the WSL launcher
                    if cfg!(windows) && sh != "sh" {
                        continue;
                    }
                    // only `sh` is sure to be there
                    let Ok(out) = Command::new(sh).args(["-c", &code]).output() else {
                        assert_ne!(sh, "sh");
                        continue;
                    };
                    let text = String::from_utf8_lossy(&out.stdout).to_string();
                    let got: Vec<&str> = text.lines().collect();
                    assert!(!got.contains(&"PWNED"), "{sh} {name} {line}\n{text}");
                    assert_eq!(got, want, "{sh} {line}");
                }
            }
        }
    }
}
