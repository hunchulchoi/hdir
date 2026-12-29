//! `docker inspect` of one container for its details view (HDIR-515): the
//! command, the answer and the summary above the whole of it. Pure.
//!
//! Unlike [`crate::docker_places`], this asks for all docker knows, the
//! values of the environment included: it is what the person asked to see.

use crate::docker::{clip, valid_id};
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

/// The one object of the answer.
pub fn parse(out: &[u8]) -> Result<Node, String> {
    let first = match serde_json::from_slice::<Node>(out) {
        Ok(Node::List(list)) => list.into_iter().next(),
        _ => None,
    };
    first.filter(|c| matches!(c, Node::Map(_))).ok_or_else(|| {
        t(
            "docker의 답을 읽지 못함",
            "docker's answer could not be read",
        )
        .into()
    })
}

/// The lines above the whole object.
pub fn summary(c: &Node) -> Vec<Spans> {
    let config = c.get("Config");
    let under = |key: &str| config.and_then(|c| c.get(key));
    let text = |n: Option<&Node>| n.and_then(Node::as_str).unwrap_or("").to_string();
    let name = text(c.get("Name"));
    let mut out = vec![
        field("ID", &text(c.get("Id"))),
        field("Name", name.strip_prefix('/').unwrap_or(&name)),
        field("Image", &text(under("Image"))),
    ];
    let words: Vec<String> = ["Entrypoint", "Cmd"]
        .into_iter()
        .flat_map(|key| words_of(under(key)))
        .map(quoted)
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
                (
                    format!(" {}", one_line(v.as_str().unwrap_or(""))),
                    Ink::Plain,
                ),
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

/// A command as docker has it: a list, or (some engines) one string.
fn words_of(n: Option<&Node>) -> Vec<&str> {
    match n {
        Some(Node::List(l)) => l.iter().filter_map(Node::as_str).collect(),
        Some(Node::Str(s)) if !s.is_empty() => vec![s],
        _ => Vec::new(),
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
    let text = |key: &str| m.get(key).and_then(Node::as_str).unwrap_or("");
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
    let mut seen: Vec<String> = Vec::new();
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
            if !seen.contains(&line) {
                seen.push(line);
            }
        }
    }
    seen.into_iter().map(|l| vec![(l, Ink::Plain)]).collect()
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
}
