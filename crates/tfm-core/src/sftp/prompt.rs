//! What ssh's questions mean. ssh gives them to tfm only as text, and some of the text comes from
//! the server, so a saved password is used only for a question that is exactly the expected one.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    /// The server isn't known yet. It can also be one on the way to the one to connect to.
    HostKey {
        host: String,
        key_type: String,
        fingerprint: String,
    },
    /// The password of exactly this user on this server.
    Password,
    Passphrase {
        key: String,
    },
    /// Anything else, such as a one-time code or the password of a server on the way.
    Other,
}

const HOST_KEY_END: &str = "(yes/no/[fingerprint])? ";

pub fn parse(text: &str, user: &str, host: &str) -> Prompt {
    if text.ends_with(HOST_KEY_END) {
        return host_key(text).unwrap_or(Prompt::Other);
    }
    let passphrase = text.strip_prefix("Enter passphrase for key '");
    if let Some(key) = passphrase.and_then(|t| t.strip_suffix("': ")) {
        return Prompt::Passphrase { key: key.into() };
    }
    if is_password(text, user, host) { Prompt::Password } else { Prompt::Other }
}

fn host_key(text: &str) -> Option<Prompt> {
    // With the address in parentheses, and a port other than 22 as in "[web]:2222".
    let host = text.strip_prefix("The authenticity of host '")?.split_once("' can't be")?.0;
    let host = host.split_once(" (").map_or(host, |(host, _)| host);
    let (key_type, rest) = text.lines().find_map(|line| line.split_once(" key fingerprint is"))?;
    let fingerprint = rest.trim_start_matches(':').trim().trim_end_matches('.');
    let known = fingerprint.starts_with("SHA256:") || fingerprint.starts_with("MD5:");
    known.then(|| Prompt::HostKey {
        host: host.into(),
        key_type: key_type.into(),
        fingerprint: fingerprint.into(),
    })
}

fn is_password(text: &str, user: &str, host: &str) -> bool {
    let who = text
        .strip_suffix("'s password: ")
        // The server's own text, which may or may not end in a space.
        .or_else(|| text.strip_prefix('(')?.trim_end_matches(' ').strip_suffix(") Password:"));
    // Neither a user's nor a server's part of this can be found by looking for the "@", because
    // user names may have one as well. So compare with what it has to be.
    let is = |user: &[u8], host: &[u8]| {
        who.map(str::as_bytes).is_some_and(|who| {
            who.strip_prefix(user)
                .and_then(|rest| rest.strip_prefix(b"@"))
                .is_some_and(|rest| rest.eq_ignore_ascii_case(host))
        })
    };
    // ssh shortens long names in the first form.
    let cut = |name: &str, n: usize| name.as_bytes()[..name.len().min(n)].to_vec();
    is(user.as_bytes(), host.as_bytes()) || is(&cut(user, 30), &cut(host, 128))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST_KEY: &str = "The authenticity of host '[127.0.0.1]:4501 ([127.0.0.1]:4501)' can't be established.\n\
        ED25519 key fingerprint is: SHA256:rpMH9TZRm40XoGffKYGMAeyTOhEeFpAFrIPk+jBtxIA\n\
        This key is not known by any other names.\n\
        Are you sure you want to continue connecting (yes/no/[fingerprint])? ";

    fn ask(text: &str) -> Prompt {
        parse(text, "pavel", "127.0.0.1")
    }

    #[test]
    fn reads_the_questions_of_openssh_10_6() {
        let fingerprint = "SHA256:rpMH9TZRm40XoGffKYGMAeyTOhEeFpAFrIPk+jBtxIA".to_string();
        let host = "[127.0.0.1]:4501".to_string();
        let host_key = Prompt::HostKey { host, key_type: "ED25519".into(), fingerprint };
        assert_eq!(ask(HOST_KEY), host_key);
        assert_eq!(ask("pavel@127.0.0.1's password: "), Prompt::Password);
        assert_eq!(ask("(pavel@127.0.0.1) Password: "), Prompt::Password);
        assert_eq!(ask("(pavel@127.0.0.1) Code: "), Prompt::Other);
        let key = "/Users/x y/id".to_string();
        assert_eq!(ask("Enter passphrase for key '/Users/x y/id': "), Prompt::Passphrase { key });
    }

    #[test]
    fn reads_the_host_question_of_older_versions() {
        // Without the colon after "is", and with a full stop.
        let text = HOST_KEY.replace("is: ", "is ").replace("txIA\n", "txIA.\n");
        assert_eq!(ask(&text), ask(HOST_KEY));
    }

    #[test]
    fn some_servers_send_no_space_after_password() {
        assert_eq!(ask("(pavel@127.0.0.1) Password:"), Prompt::Password);
        assert_eq!(ask("(pavel@127.0.0.1) Password for bank:"), Prompt::Other);
    }

    #[test]
    fn a_host_question_without_a_fingerprint_is_only_shown() {
        assert_eq!(ask("Really (yes/no/[fingerprint])? "), Prompt::Other);
    }

    #[test]
    fn another_users_or_hosts_password_is_not_ours() {
        for text in [
            "deploy@jump's password: ",
            "root@127.0.0.1's password: ",
            "pavel@127.0.0.1.evil's password: ",
            "x pavel@127.0.0.1's password: ",
            "pavel@127.0.0.1's password: again: ",
        ] {
            assert_eq!(ask(text), Prompt::Other, "{text}");
        }
    }

    #[test]
    fn a_servers_own_text_is_not_a_password() {
        assert_eq!(ask("(pavel@127.0.0.1) Password for bank: "), Prompt::Other);
        assert_eq!(ask("(pavel@127.0.0.1) pavel@127.0.0.1's password: "), Prompt::Other);
    }

    #[test]
    fn long_user_names_are_cut() {
        let user = "storageaccount.container.localuser123456";
        let text = format!("{}@web's password: ", &user[..30]);
        assert_eq!(parse(&text, user, "WEB"), Prompt::Password);
        let full = format!("{user}@web's password: ");
        assert_eq!(parse(&full, user, "web"), Prompt::Password);
        let less = format!("{}@web's password: ", &user[..29]);
        assert_eq!(parse(&less, user, "web"), Prompt::Other);
    }
}
