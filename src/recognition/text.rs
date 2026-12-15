use super::{Recognition, RecognitionKind};
use linkify::{LinkFinder, LinkKind};
use regex::Regex;
use std::{collections::BTreeMap, net::IpAddr, sync::LazyLock};

struct Patterns {
    links: LinkFinder,
    paths: Regex,
    quoted_paths: Regex,
    python: Regex,
    dotnet: Regex,
    diagnostic: Regex,
    ips: Regex,
    commits: Regex,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let mut links = LinkFinder::new();
    links.kinds(&[LinkKind::Url]);
    links.url_must_have_scheme(false);
    Patterns {
            links,
            paths: Regex::new(concat!(
                r#"(?:^|[\s\(\[<\"'`=])(?P<path>"#,
                r#"(?:[A-Za-z]:[\\/]|\\\\|/|\.{1,2}/|~/)[^\s\"'`<>|,;()\[\]:]*[^\s\"'`<>|,;()\[\]:.!?]"#,
                r#"|(?:[\p{L}\p{N}_@.+~-]+[\\/])+[^\s\"'`<>|,;()\[\]:]+"#,
                r#"|[\p{L}\p{N}_@.+~-]+\.[\p{L}][\p{L}\p{N}_+-]*"#,
                r#"|[\p{L}_][\p{L}\p{N}_@.+~-]*)"#,
                r#"(?:(?::(?P<line>[0-9]+)(?::(?P<column>[0-9]+))?)"#,
                r#"|\((?P<paren_line>[0-9]+)(?:,\s*(?P<paren_column>[0-9]+))?\))?"#,
            )).expect("valid path recognition pattern"),
            quoted_paths: Regex::new(concat!(
                r#"["'](?P<path>[^\r\n"'<>|]+)["']"#,
                r#"(?:(?::(?P<line>[0-9]+)(?::(?P<column>[0-9]+))?)"#,
                r#"|\((?P<paren_line>[0-9]+)(?:,\s*(?P<paren_column>[0-9]+))?\))?"#,
            )).expect("valid quoted path pattern"),
            python: Regex::new(r#"\bFile [\"'](?P<path>[^\"'\r\n]+)[\"'], line (?P<line>[0-9]+)"#)
                .expect("valid Python stack pattern"),
            dotnet: Regex::new(r#"\bin (?P<path>(?:[A-Za-z]:[\\/]|/)[^\r\n]+?):line (?P<line>[0-9]+)\b"#)
                .expect("valid .NET stack pattern"),
            diagnostic: Regex::new(r"^\s*:\s*(?:(?:fatal )?error|warning|note|remark|help)(?:\b|\[)")
                .expect("valid diagnostic pattern"),
            ips: Regex::new(concat!(
                r"(?:^|[^\p{L}\p{N}_.:])(?P<address>",
                r"\[[0-9A-Fa-f:.]+\](?::[0-9]+)?",
                r"|(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?::[0-9]+)?",
                r"|[0-9A-Fa-f]*:[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*)",
            )).expect("valid IP recognition pattern"),
            commits: Regex::new(r"(?:^|[^\p{L}\p{N}_])(?P<hash>[0-9a-fA-F]{7,64})\b")
                .expect("valid commit recognition pattern"),
        }
});

/// Recognize inert references in UTF-8 text. Ranges are half-open byte offsets.
///
/// More specific references win over overlapping general matches. Paths remain
/// lexical: this function does not read files, resolve a working directory, or
/// open links. File line and column numbers are one-based when present.
pub fn recognize_text(text: &str) -> Vec<Recognition> {
    let patterns = &*PATTERNS;
    let mut result = BTreeMap::new();
    for link in patterns.links.links(text) {
        // Bare hostnames are ambiguous with source filenames. Accept the
        // conventional www prefix, while keeping main.rs a filesystem path.
        if !link.as_str().contains("://") && !link.as_str().starts_with("www.") {
            continue;
        }
        insert(
            &mut result,
            Recognition::new(
                RecognitionKind::Url,
                link.start()..link.end(),
                link.as_str(),
            ),
        );
    }
    for captures in patterns
        .python
        .captures_iter(text)
        .chain(patterns.dotnet.captures_iter(text))
    {
        let whole = captures.get(0).expect("stack match");
        let Some(line) = number(captures.name("line").map(|m| m.as_str())) else {
            continue;
        };
        let mut found = Recognition::new(
            RecognitionKind::StackTrace,
            whole.start()..whole.end(),
            captures.name("path").expect("stack path").as_str(),
        );
        found.line = Some(line);
        insert(&mut result, found);
    }
    // Parse addresses before paths: dotted IPv4 addresses look like filenames.
    for captures in patterns.ips.captures_iter(text) {
        let matched = captures.name("address").expect("IP match");
        let candidate = matched.as_str().trim_end_matches('.');
        let end = matched.start() + candidate.len();
        let suffix = &text[end..];
        if suffix
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | ':'))
            || suffix
                .strip_prefix('.')
                .is_some_and(|tail| tail.chars().next().is_some_and(|c| c.is_alphanumeric()))
        {
            continue;
        }
        let Some((address, port)) = address(candidate) else {
            continue;
        };
        let mut found = Recognition::new(
            RecognitionKind::IpAddress,
            matched.start()..end,
            address.to_string(),
        );
        found.port = port;
        insert(&mut result, found);
    }
    for captures in patterns
        .quoted_paths
        .captures_iter(text)
        .chain(patterns.paths.captures_iter(text))
    {
        let path = captures.name("path").expect("path match");
        let whole = captures.get(0).expect("path match");
        let line_match = captures
            .name("line")
            .or_else(|| captures.name("paren_line"));
        let column_match = captures
            .name("column")
            .or_else(|| captures.name("paren_column"));
        let line = number(line_match.map(|m| m.as_str()));
        let column = number(column_match.map(|m| m.as_str()));
        if (line_match.is_some() && line.is_none()) || (column_match.is_some() && column.is_none())
        {
            continue;
        }
        let quoted = whole.as_str().starts_with(['"', '\'']);
        let path_text = if quoted {
            path.as_str()
        } else {
            path.as_str().trim_end_matches(['.', '!', '?'])
        };
        if path_text.is_empty() {
            continue;
        }
        if line.is_none() && !path_text.contains(['/', '\\', '.']) {
            continue;
        }
        let end = if quoted || line.is_some() {
            whole.end()
        } else {
            path.start() + path_text.len()
        };
        let start = if quoted { whole.start() } else { path.start() };
        let start_of_line = text[..start].rfind('\n').map_or(0, |n| n + 1);
        let prefix = &text[start_of_line..start];
        let kind = if line.is_some()
            && (patterns.diagnostic.is_match(&text[end..]) || prefix.trim() == "-->")
        {
            RecognitionKind::CompilerDiagnostic
        } else if line.is_some()
            && (prefix.trim_start().starts_with("at ")
                || prefix.contains(" in ")
                || text[end..].starts_with(":in "))
        {
            RecognitionKind::StackTrace
        } else {
            RecognitionKind::FilePath
        };
        let mut found = Recognition::new(kind, start..end, path_text);
        found.line = line;
        found.column = column;
        insert(&mut result, found);
    }
    for captures in patterns.commits.captures_iter(text) {
        let hash = captures.name("hash").expect("commit match");
        // SHA-1 and SHA-256 references can be abbreviated to seven characters.
        if hash.len() > 40 && hash.len() != 64 {
            continue;
        }
        // Decimal-only hashes need explicit commit context, unlike counters.
        let context = text[..hash.start()].trim_end();
        if !hash.as_str().bytes().any(|b| b.is_ascii_alphabetic())
            && context.split_whitespace().next_back() != Some("commit")
            && !context.ends_with('#')
        {
            continue;
        }
        insert(
            &mut result,
            Recognition::new(
                RecognitionKind::GitCommit,
                hash.start()..hash.end(),
                hash.as_str(),
            ),
        );
    }
    result.into_values().collect()
}

fn number(value: Option<&str>) -> Option<u32> {
    value?.parse::<u32>().ok().filter(|n| *n != 0)
}

fn address(candidate: &str) -> Option<(IpAddr, Option<u16>)> {
    if let Some(rest) = candidate.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']')?;
        let ip = host.parse::<std::net::Ipv6Addr>().ok()?;
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':')?.parse().ok()?)
        };
        return Some((ip.into(), port));
    }
    if let Ok(ip) = candidate.parse::<IpAddr>() {
        return Some((ip, None));
    }
    let (host, port) = candidate.rsplit_once(':')?;
    Some((
        host.parse::<std::net::Ipv4Addr>().ok()?.into(),
        Some(port.parse().ok()?),
    ))
}

fn insert(matches: &mut BTreeMap<usize, Recognition>, found: Recognition) {
    let before = matches.range(..=found.range.start).next_back();
    if before.is_some_and(|(_, other)| other.range.end > found.range.start) {
        return;
    }
    let after = matches.range(found.range.start..).next();
    if after.is_some_and(|(_, other)| other.range.start < found.range.end) {
        return;
    }
    matches.insert(found.range.start, found);
}
