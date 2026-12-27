// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Environment variables in typed paths, as a shell expands them: `~`, `$VAR`, `${VAR}`.

/// `input` with `~` at its start the home folder and each `$NAME` or `${NAME}` its variable's
/// value. A variable that isn't set stays as typed, as on Windows, where `%NAME%` does.
pub fn expand(input: &str, var: impl Fn(&str) -> Option<String>, home: &str) -> String {
    let input = input.trim();
    let mut out = String::with_capacity(input.len());
    let rest = match input.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            out.push_str(home.trim_end_matches('/'));
            if rest.is_empty() && home.chars().all(|c| c == '/') {
                out.push('/');
            }
            rest
        }
        _ => input,
    };
    let mut chars = rest.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        let tail = &rest[at + 1..];
        let (name, typed_len) = if let Some(braced) = tail.strip_prefix('{') {
            match braced.find('}') {
                Some(end) => (&braced[..end], end + 2),
                None => ("", 0),
            }
        } else {
            let end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(tail.len());
            (&tail[..end], end)
        };
        match var(name).filter(|_| !name.is_empty()) {
            Some(value) => {
                out.push_str(&value);
                let past = at + 1 + typed_len;
                while chars.next_if(|(i, _)| *i < past).is_some() {}
            }
            None => out.push('$'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::expand;

    #[test]
    fn variables_and_the_home_folder_expand() {
        let var = |name: &str| match name {
            "HOME" => Some("/home/me".to_owned()),
            "XDG_DATA_HOME" => Some("/home/me/.local/share".to_owned()),
            _ => None,
        };
        let ex = |input| expand(input, var, "/home/me");
        assert_eq!(ex("~"), "/home/me");
        assert_eq!(ex("  ~/Music "), "/home/me/Music");
        assert_eq!(ex("$HOME/a"), "/home/me/a");
        assert_eq!(ex("${XDG_DATA_HOME}/Trash"), "/home/me/.local/share/Trash");
        assert_eq!(ex("$XDG_DATA_HOME.bak"), "/home/me/.local/share.bak");
        // Unknown and malformed stay as typed.
        assert_eq!(ex("$NOPE/x"), "$NOPE/x");
        assert_eq!(ex("${HOME"), "${HOME");
        assert_eq!(ex("a$"), "a$");
        assert_eq!(ex("~other/x"), "~other/x");
        assert_eq!(ex("/tmp/日本$HOME"), "/tmp/日本/home/me");
        assert_eq!(ex("${名前}x"), "${名前}x");
        assert_eq!(expand("~", var, "/"), "/");
    }
}
