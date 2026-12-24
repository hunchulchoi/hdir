//! Pushing a branch for the Git pane (HDIR-329, `docs/git.md` §6): first where
//! it would go and what, to be asked about.

use crate::i18n::t;

/// Where git would connect to for an address in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Server,
    /// A repository on this computer, or on a drive of it: git starts the
    /// receiving side here, and that runs the hooks of that repository.
    Folder,
}

/// What `address` is for git, or why hdir does not push there. The setting is
/// not one that is asked about, but its value alone can start a program:
/// `name::x` starts `git-remote-name`.
pub fn kind(address: &str) -> Result<Kind, String> {
    kind_on(address, cfg!(windows))
}

fn kind_on(address: &str, windows: bool) -> Result<Kind, String> {
    let of_a_scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    let end = address.find(|c| !of_a_scheme(c)).unwrap_or(address.len());
    let (scheme, rest) = address.split_at(end);
    if rest.starts_with("::") {
        return Err(crate::tr!(
            "주소가 프로그램 git-remote-{scheme}을(를) 실행하는 것이라 여기서 push하지 않습니다. 터미널에서 하세요",
            "The address starts the program git-remote-{scheme}, so there is no push to it here. Use a terminal"
        ));
    }
    let wrong = || {
        t(
            "원격의 주소가 올바르지 않음",
            "The address of the remote is not valid",
        )
        .to_string()
    };
    // (ssh would take such a host for an option)
    let server = |from: &str| {
        let host = &from[..from.find(['/', '\\', ':']).unwrap_or(from.len())];
        // (the login may have a `:` in it)
        let whole = &from[..from.find(['/', '\\']).unwrap_or(from.len())];
        let last = whole.rsplit_once('@').map_or(host, |(_, host)| host);
        match [host, last]
            .iter()
            .any(|h| h.is_empty() || h.starts_with('-'))
        {
            true => Err(wrong()),
            false => Ok(Kind::Server),
        }
    };
    if address.is_empty() || address.starts_with('-') {
        return Err(wrong());
    }
    if rest.starts_with("://") {
        return match scheme.to_ascii_lowercase().as_str() {
            "https" | "http" | "ssh" | "git" | "git+ssh" | "ssh+git" => server(&rest[3..]),
            "file" => Ok(Kind::Folder),
            _ => Err(crate::tr!(
                "hdir가 모르는 주소 {scheme}://에는 push하지 않습니다. 터미널에서 하세요",
                "hdir does not know addresses with {scheme}://, so there is no push to it here. Use a terminal"
            )),
        };
    }
    // `host:path`, but `C:\x` is a folder there
    let drive = windows && scheme.len() == 1 && rest.starts_with(':');
    let colon = address.find(':');
    let slash = address.find(['/', '\\']).unwrap_or(address.len());
    match colon {
        Some(colon) if colon < slash && !drive => server(address),
        _ => Ok(Kind::Folder),
    }
}

/// `address` to be read on the screen, without what logs in: `None` where it
/// is not clear which part that is.
pub fn without_login(address: &str) -> Option<String> {
    let Some((scheme, rest)) = address.split_once("://") else {
        return Some(address.into());
    };
    // (a token may be there too)
    let (rest, more) = match rest.find(['?', '#']) {
        Some(at) => (&rest[..at], "?…"),
        None => (rest, ""),
    };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (login, host) = host.rsplit_once('@').unwrap_or(("", host));
    // a password with a `/` in it is cut in two by that
    let port = host.rsplit_once(':').map_or("", |(_, port)| port);
    let odd = !host.ends_with(']') && !port.chars().all(|c| c.is_ascii_digit());
    if odd && path.contains('@') {
        return None;
    }
    let login = match login.split_once(':') {
        _ if login.is_empty() => String::new(),
        // the name of a user at a server for ssh says where it goes
        None if scheme.to_ascii_lowercase().contains("ssh") => format!("{login}@"),
        _ => "…@".into(),
    };
    Some(format!("{scheme}://{login}{host}{path}{more}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_a_server_or_a_folder() {
        for server in [
            "https://h/x",
            "HTTP://h/x",
            "ssh://git@h:22/x",
            "git@h:x/y.git",
            "host:x",
            "https://user:-secret@h/x",
            "host:C:/x",
        ] {
            assert_eq!(kind_on(server, true), Ok(Kind::Server), "{server}");
        }
        for folder in [
            "../r.git",
            "/srv/r",
            "file:///srv/r",
            "./a:b",
            r"\\srv\r",
            "한글",
        ] {
            assert_eq!(kind_on(folder, true), Ok(Kind::Folder), "{folder}");
        }
        // a drive, or a host with a short name
        assert_eq!(kind_on(r"C:\r", true), Ok(Kind::Folder));
        assert_eq!(kind_on("c:r", true), Ok(Kind::Folder));
        assert_eq!(kind_on("c:r", false), Ok(Kind::Server));
    }

    #[test]
    fn an_address_that_starts_a_program_is_none() {
        for (address, name) in [
            ("foo::bar", "git-remote-foo"),
            ("ext::sh -c x", "git-remote-ext"),
        ] {
            assert!(kind(address).unwrap_err().contains(name));
        }
        assert!(kind("foo://h/x").unwrap_err().contains("foo://"));
        for odd in [
            "",
            "-x",
            "--upload-pack=x",
            "::x",
            "-h:x",
            "git@-oProxyCommand=x:y",
            "ssh://-oProxyCommand=x/y",
            "ssh://git@-h/y",
            "https:///x",
        ] {
            assert!(kind(odd).is_err(), "{odd}");
        }
    }

    #[test]
    fn no_login_is_shown() {
        for (address, shown) in [
            ("https://h/x", "https://h/x"),
            ("https://user:secret@h/x", "https://…@h/x"),
            ("https://secret@h/@scope/x", "https://…@h/@scope/x"),
            ("https://a@b:secret@h:8443/x", "https://…@h:8443/x"),
            ("https://h/x?token=secret", "https://h/x?…"),
            ("ssh://git@h/x", "ssh://git@h/x"),
            ("ssh://git:secret@h/x", "ssh://…@h/x"),
            ("https://[::1]/a@b", "https://[::1]/a@b"),
            ("https://[::1]:80/a@b", "https://[::1]:80/a@b"),
            ("git@h:x", "git@h:x"),
            ("../r.git", "../r.git"),
        ] {
            assert_eq!(without_login(address).as_deref(), Some(shown), "{address}");
        }
        assert_eq!(without_login("https://user:sec/ret@h/x"), None);
    }
}
