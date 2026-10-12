fn forward_match(name: &str, pattern: &str) -> Option<usize> {
    let mut name = name;
    let mut pattern = pattern;
    while let Some(sch) = name.chars().next() {
        let Some(mch) = pattern.chars().next() else {
            return None;
        };
        match mch {
            '?' | '>' => {
                if matches!(sch, '\\' | '/') {
                    return None;
                }
                name = &name[sch.len_utf8()..];
                pattern = &pattern[1..];
            }
            '*' | '<' => {
                if matches!(sch, '\\' | '/') {
                    pattern = &pattern[1..];
                    continue;
                }
                if let Some(r) = forward_match(name, &pattern[1..]) {
                    return Some(r);
                }
                return forward_match(&name[sch.len_utf8()..], pattern);
            }
            _ => {
                if !sch.to_uppercase().eq(mch.to_uppercase()) {
                    return None;
                }
                name = &name[sch.len_utf8()..];
                pattern = &pattern[1..];
            }
        }
    }
    while let Some(c) = pattern.chars().next()
        && (c == '*' || c == '<')
    {
        pattern = &pattern[1..];
    }
    Some(pattern.len())
}

pub fn is_match(name: &str, pattern: &str) -> bool {
    partial_match(name, pattern).is_some_and(|rem| rem.is_empty())
}

pub fn partial_match<'a>(name: &str, pattern: &'a str) -> Option<&'a str> {
    let mut name = name;
    while let Some(rest) = name.strip_prefix('.') {
        name = rest;
    }
    let pattern = match pattern.strip_suffix(".*") {
        Some(stripped) if pattern.len() > 2 => stripped,
        _ => pattern,
    };
    forward_match(name, pattern).map(|rem| &pattern[pattern.len() - rem..])
}

#[cfg(test)]
mod tests {
    use crate::wildcard::{is_match, partial_match};

    #[test]
    fn full_match_returns_true() {
        assert!(is_match("foo.txt", "*.txt"));
        assert!(is_match("FOO.txt", "foo.txt"));
        assert!(is_match("foo", "foo*"));
        assert!(is_match("foo.txt", "foo*"));
        assert!(is_match("foo", "foo*.*"));
        assert!(is_match("foox.txt", "foo?.txt"));
    }

    #[test]
    fn match_mismatch_returns_false() {
        assert!(!is_match("foo.txt", "*.md"));
        assert!(!is_match("foo.txt", "foo?.txt"));
        assert!(!is_match("footxt", "fo?.txt"));
        assert!(!is_match("abc", "zzz"));
    }

    #[test]
    fn partial_match_returns_remainder() {
        assert_eq!(partial_match("foo.txt", "*.txt").unwrap(), "");
        assert_eq!(partial_match("bar", "*").unwrap(), "");
        assert_eq!(partial_match("bar", "*\\quux").unwrap(), "\\quux");
        assert_eq!(partial_match("weapons", "*.nif").unwrap(), ".nif");
    }

    #[test]
    fn partial_match_mismatch_returns_none() {
        assert!(partial_match("abc", "zzz").is_none());
    }

    #[test]
    fn partial_match_lead_dot_ignored() {
        assert_eq!("", partial_match(".foo", "foo").unwrap());
    }

    #[test]
    fn dos_wildcards_behave_like_star() {
        assert!(is_match("foo.txt", "foo<txt"));
        assert!(is_match("foo.txt", "foo>txt"));
    }
}
