//! `docker inspect` of one container for its details view (HDIR-515): the
//! command, the answer and the summary above the whole of it. Pure.
//!
//! Unlike [`crate::docker_places`], this asks for all docker knows, the
//! values of the environment included: it is what the person asked to see.

use std::collections::HashSet;

use crate::docker::{clip, valid_id};
use crate::envfile::MASK;
use crate::fold_view::{Ink, Node, Spans, one_line};
use crate::i18n::t;

/// The command that asks about container `id`.
pub fn args(id: &str) -> Result<Vec<String>, String> {
    if !valid_id(id) {
        return Err(crate::tr!(
            "컨테이너 ID가 아님: {}",
            "Not a container id: {}",
            clip(id, 80)
        ));
    }
    let head = ["inspect", "--type", "container", "--", id];
    Ok(head.map(String::from).to_vec())
}

/// A longer answer is not read: a container's is some tens of KiB.
const CAP: usize = 2 << 20;

/// The one object of the answer.
pub fn parse(out: &[u8]) -> Result<Node, String> {
    if out.len() > CAP {
        return Err(t(
            "docker의 답이 너무 큼: 2 MiB를 넘음",
            "docker's answer is too large: over 2 MiB",
        )
        .into());
    }
    // (cut, broken or too deeply nested: serde says which, and where)
    let answer = serde_json::from_slice::<Node>(out).map_err(|e| {
        crate::tr!(
            "docker의 답이 JSON이 아님: {e}",
            "docker's answer is not JSON: {e}"
        )
    })?;
    let first = match answer {
        Node::List(list) => list.into_iter().next(),
        _ => None,
    };
    first.filter(|c| matches!(c, Node::Map(_))).ok_or_else(|| {
        t(
            "docker의 답에 컨테이너가 없음",
            "no container in docker's answer",
        )
        .into()
    })
}

/// The object with its secrets behind [`Node::Hidden`]: every value of the
/// environment, as the `.env` views hide every value, the values of the words
/// of a command, the labels and the options of the log driver that name a
/// password or the like, and the logins in addresses.
pub fn mask(c: Node) -> Node {
    match c {
        Node::Map(m) => Node::Map(
            m.into_iter()
                .map(|(key, v)| {
                    let v = match (key.as_str(), v) {
                        ("Env", Node::List(l)) => Node::List(l.into_iter().map(entry).collect()),
                        ("Cmd" | "Args" | "Entrypoint" | "CreateCommand" | "Test", v) => command(v),
                        ("Labels", Node::Map(m)) => named(m),
                        ("LogConfig", Node::Map(m)) => Node::Map(
                            m.into_iter()
                                .map(|(key, v)| match v {
                                    Node::Map(options) => (key, named(options)),
                                    v => (key, v),
                                })
                                .collect(),
                        ),
                        (_, v) => mask(v),
                    };
                    (key, v)
                })
                .collect(),
        ),
        Node::List(l) => Node::List(l.into_iter().map(mask).collect()),
        Node::Str(s) => match masked_urls(&s) {
            Some(masked) => hidden(masked, Node::Str(s)),
            None => Node::Str(s),
        },
        other => other,
    }
}

fn hidden(masked: String, real: Node) -> Node {
    Node::Hidden {
        masked,
        real: Box::new(real),
    }
}

/// `NAME=value` of the environment: the name stays, an empty value too.
fn entry(n: Node) -> Node {
    match n {
        Node::Str(s) => match s.split_once('=') {
            Some((name, value)) if !value.is_empty() => {
                hidden(format!("{name}={MASK}"), Node::Str(s))
            }
            _ => Node::Str(s),
        },
        Node::Null => Node::Null,
        other => hidden(MASK.into(), other),
    }
}

/// The words of a command: a list of them, or one string.
fn command(n: Node) -> Node {
    let mut before = Before::Nothing;
    let mut word = |n: Node| {
        let Node::Str(s) = n else {
            return mask(n);
        };
        match masked_word(&s, &mut before) {
            Some(masked) => hidden(masked, Node::Str(s)),
            None => Node::Str(s),
        }
    };
    match n {
        Node::List(l) => Node::List(l.into_iter().map(word).collect()),
        other => word(other),
    }
}

/// What the word before says about the next one.
#[derive(Clone, Copy, PartialEq)]
enum Before {
    Nothing,
    /// `--password`: the next is its value.
    Secret,
    /// `-e`: the next is an entry of the environment.
    Env,
}

/// Whether a flag or a variable of this name holds something to hide.
fn secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "pass",
        "pwd",
        "token",
        "secret",
        "key",
        "credential",
        "auth",
    ]
    .iter()
    .any(|part| name.contains(part))
}

/// `word` with its secrets masked (`None`: it has none). It may be a whole
/// shell line, so each part between blanks is looked at.
fn masked_word(word: &str, before: &mut Before) -> Option<String> {
    let mut out = String::new();
    let mut found = false;
    for piece in word.split_inclusive(char::is_whitespace) {
        let part = piece.trim_end();
        let blank = &piece[part.len()..];
        if part.is_empty() {
            out.push_str(piece);
            continue;
        }
        let was = std::mem::replace(before, Before::Nothing);
        // (where the name's `=` is: `--env=NAME=value` has two)
        let skip = if part.starts_with("--env=") { 6 } else { 0 };
        let split = part[skip..].find('=').map(|i| skip + i);
        // (what a secret flag is followed by, a `=` in it or not)
        let value_of_flag = was == Before::Secret && !part.starts_with('-');
        let masked = match split {
            _ if value_of_flag => Some((MASK.to_string(), part)),
            Some(i) => {
                let (name, value) = (&part[..i], &part[i + 1..]);
                let secret = was == Before::Env || skip > 0 || secret_name(name);
                (secret && !value.is_empty()).then(|| (format!("{name}={MASK}"), value))
            }
            None => {
                if matches!(part, "-e" | "--env") {
                    *before = Before::Env;
                } else if part.starts_with('-') && secret_name(part) {
                    *before = Before::Secret;
                }
                None
            }
        };
        match masked {
            Some((masked, value)) => {
                found = true;
                out.push_str(&masked);
                // a quoted value that goes on over blanks: nothing after it
                // is shown
                let open = value.starts_with(['"', '\'']) && !value[1..].contains(&value[..1]);
                if open {
                    break;
                }
                out.push_str(blank);
            }
            None => match masked_urls(part) {
                Some(masked) => {
                    found = true;
                    out.push_str(&masked);
                    out.push_str(blank);
                }
                None => out.push_str(piece),
            },
        }
    }
    found.then_some(out)
}

/// `text` with the logins in its addresses masked (`None`: it has none):
/// the password of `scheme://user:password@host`, and what stands before
/// the `@` of a web address (a token).
fn masked_urls(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut shown = 0;
    let mut from = 0;
    while let Some(i) = text[from..].find("://") {
        let web = text[..from + i].ends_with("http") || text[..from + i].ends_with("https");
        from += i + 3;
        let Some(login) = login_of(&text[from..]) else {
            continue;
        };
        let user = match login.split_once(':') {
            Some((_, "")) => continue,
            Some((user, _)) => user.len() + 1,
            None if web => 0,
            None => continue,
        };
        out.push_str(&text[shown..from + user]);
        out.push_str(MASK);
        shown = from + login.len();
        from = shown;
    }
    (shown > 0).then(|| out + &text[shown..])
}

/// What stands before the `@` of an address (`after`: from its `://` on).
fn login_of(after: &str) -> Option<&str> {
    let blank = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>');
    // (a login is not long: many addresses in one long word stay cheap)
    let most = after.char_indices().take(1024);
    let end = most
        .take_while(|&(_, c)| !blank(c))
        .last()
        .map_or(0, |(i, c)| i + c.len_utf8());
    let word = &after[..end];
    let host = &word[..word.find(['/', '?', '#']).unwrap_or(end)];
    let at = host.rfind('@').or_else(|| {
        // a password may hold a `/`; what follows the `:` of a host is a port
        let (user, rest) = host.split_once(':')?;
        let port = rest.bytes().all(|b| b.is_ascii_digit());
        (!port && !user.starts_with('['))
            .then(|| word.rfind('@'))
            .flatten()
    })?;
    Some(&word[..at]).filter(|l| !l.is_empty())
}

/// The values of labels or options: hidden where the name says so.
fn named(m: Vec<(String, Node)>) -> Node {
    let value = |(key, v): (String, Node)| {
        let v = match v {
            Node::Str(s) if !s.is_empty() && secret_name(&key) => hidden(MASK.into(), Node::Str(s)),
            v => mask(v),
        };
        (key, v)
    };
    Node::Map(m.into_iter().map(value).collect())
}

/// The lines above the whole object.
pub fn summary(c: &Node) -> Vec<Spans> {
    let config = c.get("Config");
    let under = |key: &str| config.and_then(|c| c.get(key));
    let text = |n: Option<&Node>| n.map_or("", shown).to_string();
    let name = text(c.get("Name"));
    let mut out = vec![
        field("ID", &text(c.get("Id"))),
        field("Name", name.strip_prefix('/').unwrap_or(&name)),
        field("Image", &text(under("Image"))),
    ];
    let words: Vec<String> = ["Entrypoint", "Cmd"]
        .into_iter()
        .flat_map(|key| words_of(under(key)))
        .collect();
    out.push(field(
        "Command",
        &if words.is_empty() {
            "none".into()
        } else {
            words.join(" ")
        },
    ));

    let mut labels: Vec<(&String, &Node)> = match under("Labels") {
        Some(Node::Map(m)) => m.iter().map(|(k, v)| (k, v)).collect(),
        _ => Vec::new(),
    };
    labels.sort_by(|a, b| a.0.cmp(b.0));
    let labels = labels
        .into_iter()
        .map(|(k, v)| {
            vec![
                (format!("  {}:", one_line(k)), Ink::LabelKey),
                (format!(" {}", one_line(shown(v))), Ink::Plain),
            ]
        })
        .collect();
    section(&mut out, "Labels", labels);

    let mounts = match c.get("Mounts") {
        Some(Node::List(l)) => l.iter().map(mount).collect(),
        _ => Vec::new(),
    };
    section(&mut out, "Mounts", mounts);
    section(&mut out, "Ports", ports(c));
    out.push(Vec::new());
    out
}

/// A text as it is shown before it is asked for.
fn shown(n: &Node) -> &str {
    match n {
        Node::Hidden { masked, .. } => masked,
        n => n.as_str().unwrap_or(""),
    }
}

fn field(label: &str, value: &str) -> Spans {
    vec![
        (format!("{label}:"), Ink::Bold),
        (format!(" {}", one_line(value)), Ink::Plain),
    ]
}

/// A label over its lines, or `label: none`.
fn section(out: &mut Vec<Spans>, label: &str, lines: Vec<Spans>) {
    if lines.is_empty() {
        out.push(field(label, "none"));
    } else {
        out.push(vec![(format!("{label}:"), Ink::Bold)]);
        out.extend(lines);
    }
}

/// A command as docker has it: a list, or (some engines) one string. Each
/// word as a shell would need it typed; a masked one as it is.
fn words_of(n: Option<&Node>) -> Vec<String> {
    let word = |n: &Node| match n {
        Node::Str(s) => Some(quoted(s)),
        Node::Hidden { masked, .. } => Some(masked.clone()),
        _ => None,
    };
    match n {
        Some(Node::List(l)) => l.iter().filter_map(word).collect(),
        Some(Node::Str(s)) if s.is_empty() => Vec::new(),
        Some(n) => word(n).into_iter().collect(),
        None => Vec::new(),
    }
}

/// As a shell would need it typed.
fn quoted(word: &str) -> String {
    let safe = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-:+=,@%".contains(c));
    if safe {
        word.into()
    } else {
        String::from_utf8_lossy(&crate::remote::sh_quote(word.as_bytes())).into_owned()
    }
}

fn mount(m: &Node) -> Spans {
    let text = |key: &str| m.get(key).map_or("", shown);
    let from = match text("Source") {
        "" => text("Type"),
        source => source,
    };
    let mode = match m.get("RW") {
        Some(Node::Bool(false)) => "ro",
        _ => "rw",
    };
    let line = format!("  {from} → {} ({mode})", text("Destination"));
    vec![(one_line(&line), Ink::Plain)]
}

/// The published ports, each once (docker names IPv4 and IPv6 apart). One
/// that is only exposed is not listed.
fn ports(c: &Node) -> Vec<Spans> {
    let ports = c.get("NetworkSettings").and_then(|n| n.get("Ports"));
    let Some(Node::Map(ports)) = ports else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (inside, bound) in ports {
        let Node::List(bound) = bound else {
            continue;
        };
        for b in bound {
            let text = |key: &str| b.get(key).and_then(Node::as_str).unwrap_or("");
            let host = match text("HostIp") {
                "" | "0.0.0.0" | "::" => String::new(),
                ip if ip.contains(':') => format!("[{ip}]:"),
                ip => format!("{ip}:"),
            };
            let line = one_line(&format!("  {host}{}: {inside}", text("HostPort")));
            if seen.insert(line.clone()) {
                out.push(vec![(line, Ink::Plain)]);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789ab";

    pub const FULL: &str = r#"[{
      "Id": "0123456789abcdef",
      "Path": "/docker-entrypoint.sh",
      "Name": "/web",
      "Config": {
        "Image": "nginx:latest",
        "Entrypoint": ["/docker-entrypoint.sh"],
        "Cmd": ["nginx", "-g", "daemon off;", "it's", "한글"],
        "Labels": {"z.last": "2", "a.first": "line\nbreak"}
      },
      "Mounts": [
        {"Type": "bind", "Source": "/srv/my app", "Destination": "/data", "RW": true},
        {"Type": "volume", "Source": "/var/lib/docker/volumes/v/_data", "Destination": "/v", "RW": false}
      ],
      "NetworkSettings": {"Ports": {
        "80/tcp": [{"HostIp": "0.0.0.0", "HostPort": "8080"}, {"HostIp": "::", "HostPort": "8080"}],
        "443/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8443"}],
        "53/udp": [{"HostIp": "::1", "HostPort": "53"}],
        "6379/tcp": null
      }}
    }]"#;

    fn text(lines: &[Spans]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.iter().map(|(t, _)| t.as_str()).collect())
            .collect()
    }

    fn of(json: &str) -> Vec<String> {
        text(&summary(&parse(json.as_bytes()).unwrap()))
    }

    #[test]
    fn the_command_asks_for_one_container_and_takes_no_option_for_an_id() {
        assert_eq!(
            args(ID).unwrap(),
            ["inspect", "--type", "container", "--", ID]
        );
        for bad in ["--help", "a b", "0123456789ab'; rm -rf /", ""] {
            assert!(args(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_summary_of_a_container() {
        let want = [
            "ID: 0123456789abcdef",
            "Name: web",
            "Image: nginx:latest",
            "Command: /docker-entrypoint.sh nginx -g 'daemon off;' 'it'\\''s' '한글'",
            "Labels:",
            "  a.first: line\\nbreak",
            "  z.last: 2",
            "Mounts:",
            "  /srv/my app → /data (rw)",
            "  /var/lib/docker/volumes/v/_data → /v (ro)",
            "Ports:",
            "  8080: 80/tcp",
            "  127.0.0.1:8443: 443/tcp",
            "  [::1]:53: 53/udp",
            "",
        ];
        assert_eq!(of(FULL), want);
    }

    #[test]
    fn a_container_with_none_of_each_and_one_with_nothing_at_all() {
        let none = r#"[{"Id":"i","Name":"/n","Config":{"Image":"x","Entrypoint":null,"Cmd":null,"Labels":{}},
            "Mounts":[],"NetworkSettings":{"Ports":{"80/tcp":null}}}]"#;
        let want = [
            "ID: i",
            "Name: n",
            "Image: x",
            "Command: none",
            "Labels: none",
            "Mounts: none",
            "Ports: none",
            "",
        ];
        assert_eq!(of(none), want);
        // wrong types (other engines differ): no panic
        let odd = of(
            r#"[{"Id":1,"Config":{"Entrypoint":"sh","Cmd":"x","Labels":[]},"Mounts":{},"NetworkSettings":7}]"#,
        );
        assert!(odd.contains(&"Command: sh x".to_string()), "{odd:?}");
        assert!(odd.contains(&"Ports: none".to_string()), "{odd:?}");
    }

    #[test]
    fn an_answer_that_is_no_container_is_an_error() {
        for bad in ["", "[]", "{", "[1]", "Error: no such object"] {
            assert!(parse(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_cut_or_broken_answer_says_why() {
        let cut = &FULL[..FULL.len() / 2];
        let why = parse(cut.as_bytes()).unwrap_err();
        assert!(why.contains("JSON") && why.contains("line"), "{why}");
        let deep = format!("[{}{}]", "[".repeat(200), "]".repeat(200));
        let why = parse(deep.as_bytes()).unwrap_err();
        assert!(why.contains("JSON") && why.contains("line"), "{why}");
        let big = format!(r#"[{{"a":"{}"}}]"#, "x".repeat(2 << 20));
        let why = parse(big.as_bytes()).unwrap_err();
        assert!(why.contains("2 MiB"), "{why}");
    }

    #[test]
    fn many_ports_are_each_listed_once() {
        let port = |i: u32| {
            format!(
                r#""{i}/tcp":[{{"HostIp":"0.0.0.0","HostPort":"{i}"}},{{"HostIp":"::","HostPort":"{i}"}}]"#
            )
        };
        let all: Vec<_> = (0..3000).map(port).collect();
        let json = format!(
            r#"[{{"NetworkSettings":{{"Ports":{{{}}}}}}}]"#,
            all.join(",")
        );
        let lines = of(&json);
        assert_eq!(lines.iter().filter(|l| l.ends_with("/tcp")).count(), 3000);
    }

    const SECRETS: &str = r#"[{
      "Path": "redis-server",
      "Args": ["--requirepass", "hunter2", "--port", "6379"],
      "Config": {
        "Env": ["PASSWORD=hunter2", "PATH=/bin", "EMPTY=", "BARE"],
        "Entrypoint": "run --token=tok123",
        "Cmd": ["--password=hunter2", "sh -c 'DB_SECRET=s3 app'", "--name=web",
          "--requirepass", "dGVzdA==", "--token", "abc=def"],
        "CreateCommand": ["podman", "run", "-e", "K=v4lue", "--env=L=other", "img"],
        "Healthcheck": {"Test": ["CMD", "ping", "--pass=pingpw"]}
      }
    }]"#;

    #[test]
    fn a_password_in_an_address_is_hidden_wherever_it_stands() {
        let shown = |s: &str| masked_urls(s).unwrap_or_else(|| s.to_string());
        for (text, want) in [
            ("postgres://u:pw@db/x", "postgres://u:••••••••@db/x"),
            ("redis://:pw@h:6379", "redis://:••••••••@h:6379"),
            // (a password with a `/` or an `@` of its own)
            ("amqp://u:p/w@h", "amqp://u:••••••••@h"),
            ("amqp://u:p@w@h/v", "amqp://u:••••••••@h/v"),
            // a token in the place of the user
            (
                "https://ghp_x@github.com/a",
                "https://••••••••@github.com/a",
            ),
            (
                "two http://a:b@c, http://d:e@f ok",
                "two http://a:••••••••@c, http://d:••••••••@f ok",
            ),
            (
                "curl 'http://u:p@h/' failed",
                "curl 'http://u:••••••••@h/' failed",
            ),
            ("한글://사용자:암호@서버", "한글://사용자:••••••••@서버"),
        ] {
            assert_eq!(shown(text), want);
        }
        for plain in [
            "http://host:8080/path",
            "http://host:8080/mail@x",
            "http://host/?q=a:b@c",
            "ssh://git@host/r",
            "http://u:@h",
            "://",
            "a@b://",
            "",
        ] {
            assert_eq!(masked_urls(plain), None, "{plain}");
        }
    }

    #[test]
    fn labels_and_the_options_of_the_log_driver_hide_what_is_named_a_secret() {
        let all = r#"[{"Args": ["--db", "DSN=mysql://u:pw1@h/x", "mysql://u:pw2@h"],
          "Config": {"Labels": {"api.token": "pw3", "db": "http://u:pw4@h", "a": "b", "key": ""}},
          "HostConfig": {"LogConfig": {"Type": "splunk", "Config": {"splunk-token": "pw5", "tag": "t"}}},
          "State": {"Health": {"Log": [{"Output": "no http://u:pw6@h/"}]}}}]"#;
        let c = mask(parse(all.as_bytes()).unwrap());
        let json = c.to_json();
        assert!(!json.contains("pw"), "{json}");
        for kept in [
            "DSN=mysql://u:",
            "\"a\": \"b\"",
            "\"key\": \"\"",
            "splunk",
            "\"t\"",
        ] {
            assert!(json.contains(kept), "{kept}: {json}");
        }
        let head = text(&summary(&c)).join("\n");
        assert!(!head.contains("pw"), "{head}");
        assert!(head.contains("api.token: ••••••••"), "{head}");
        assert!(head.contains("db: http://u:••••••••@h"), "{head}");
    }

    #[test]
    fn env_values_and_secret_words_are_hidden_and_names_stay() {
        let c = mask(parse(SECRETS.as_bytes()).unwrap());
        let json = c.to_json();
        for secret in [
            "hunter2", "/bin", "tok123", "s3 app", "v4lue", "other", "pingpw", "dGVzdA", "abc",
            "def",
        ] {
            assert!(!json.contains(secret), "{secret}: {json}");
        }
        for kept in [
            "PASSWORD=••••••••",
            "PATH=••••••••",
            "\"EMPTY=\"",
            "\"BARE\"",
            "--password=••••••••",
            "--token=••••••••",
            "DB_SECRET=••••••••",
            "K=••••••••",
            "--env=L=••••••••",
            "--requirepass",
            "--name=web",
            "6379",
        ] {
            assert!(json.contains(kept), "{kept}: {json}");
        }
        let command = text(&summary(&c))
            .into_iter()
            .find(|l| l.starts_with("Command:"))
            .unwrap();
        assert!(command.contains("--password=••••••••"), "{command}");
        for secret in ["hunter2", "tok123", "dGVzdA", "abc", "def"] {
            assert!(!command.contains(secret), "{secret}: {command}");
        }
    }
}
