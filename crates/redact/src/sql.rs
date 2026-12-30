//! `INSERT INTO users (login, password) VALUES ('bob', 'x')`: the names stand in another list.

use crate::keys::{looks_random, value_is_harmless};
use crate::{is_secret_key, learn, quoted_span, re, MASK};
use regex::Regex;
use std::sync::OnceLock;

pub(crate) const INSERT: [&str; 5] = ["nsert", "NSERT", "eplace", "EPLACE", "Key ("];
pub(crate) const UPDATE: [&str; 2] = ["pdate ", "PDATE "];

pub(crate) fn mask_insert(input: &str, learned: &mut Vec<String>) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    static LIST: OnceLock<Regex> = OnceLock::new();
    if !INSERT.iter().any(|w| input.contains(w)) {
        return None;
    }
    // INSERT … (a, b) VALUES (…), REPLACE …, INSERT … (a, b) SELECT …, Key (a, b)=(…)
    let insert = RE.get_or_init(|| {
        re(concat!(
            r"(?i)(?:\b(?:insert|replace)\s+[^()]{1,200}\(([^()]*)\)\s*",
            r"(?:output\s[^()]{1,100})?(?:values\s*|(select)\s+(?:all\s+|distinct\s+)?)|\bKey \(([^()]*)\)=)"
        ))
    });
    let mut out = String::new();
    let mut copied = 0;
    for c in insert.captures_iter(input) {
        let table = c[0].split('(').next().unwrap_or("").trim_end();
        let table = table.rsplit([' ', '.']).next().unwrap_or("");
        let table = table.trim_matches(['"', '`', '[', ']', '\\']);
        let columns = c.get(1).or(c.get(3)).map_or("", |m| m.as_str());
        let secret: Vec<Option<String>> = columns
            .split(',')
            .map(|n| n.trim().trim_matches(['"', '`', '[', ']', '\\']))
            .map(|n| match n {
                "key" => format!("{table}.key"),
                _ => n.to_string(),
            })
            .map(|n| is_secret_key(&n).then_some(n))
            .collect();
        if secret.iter().all(Option::is_none) {
            continue;
        }
        // An open quote of the statement before may have run into this one
        let mut at = c.get(0).map_or(0, |m| m.end()).max(copied);
        // A SELECT list has no parentheses around it
        let mut depth = usize::from(c.get(2).is_some());
        let mut column = 0usize;
        // INSERT … VALUES (?, ?)  ["bob", "x"]
        let mut bound = Vec::new();
        while let Some(b) = input.as_bytes().get(at) {
            let name = secret.get(column).cloned().flatten().filter(|_| depth > 0);
            let literal = Some(at)
                .filter(|&at| depth > 0 && bound.is_empty() && input.is_char_boundary(at))
                .and_then(|at| quoted_span(input, at));
            if let Some((from, to, next)) = literal {
                if name.is_some_and(|n| !value_is_harmless(&n, &input[from..to], true)) {
                    learn(&input[from..to], learned);
                    out.push_str(&input[copied..from]);
                    out.push_str(MASK);
                    copied = to;
                }
                at = next;
                continue;
            }
            match b {
                b'(' => {
                    depth += 1;
                    if depth == 1 {
                        column = 0;
                    }
                }
                b')' if depth == 0 => break,
                b')' if depth == 1 && !bound.is_empty() => break,
                b')' => depth -= 1,
                b';' => break,
                b',' if depth == 1 => column += 1,
                b'"' | b'\'' | b'`' if !bound.is_empty() => break,
                b'?' | b'$' | b'%' | b'@' | b':' if depth == 1 => {
                    bound.extend(name.map(|_| column))
                }
                _ if depth == 1 && !b.is_ascii_whitespace() => {
                    // Laravel prints the values without quotes
                    let len = input[at..]
                        .find([',', ')', '\n'])
                        .unwrap_or(input.len() - at);
                    let to = at + input[at..at + len].trim_end().len();
                    let v = &input[at..to];
                    if name.is_some_and(|n| {
                        looks_random(v) && !v.contains('(') && !value_is_harmless(&n, v, true)
                    }) {
                        learn(v, learned);
                        out.push_str(&input[copied..at]);
                        out.push_str(MASK);
                        copied = to;
                    }
                    if !v.contains('(') {
                        at = to.max(at + 1);
                        while !input.is_char_boundary(at) {
                            at += 1;
                        }
                        continue;
                    }
                }
                _ => {}
            }
            at += 1;
            while !input.is_char_boundary(at) {
                at += 1;
            }
        }
        // The list of the bound values
        if bound.is_empty() || at >= input.len() {
            continue;
        }
        // DETAIL: parameters: $1 = 'bob', $2 = 'x'
        for i in &bound {
            let mark = format!("${} = '", i + 1);
            let Some(from) = input[at..].find(&mark).map(|n| at + n + mark.len()) else {
                break;
            };
            let to = input[from..].find('\'').map_or(input.len(), |n| from + n);
            if from >= copied && !value_is_harmless("password", &input[from..to], true) {
                learn(&input[from..to], learned);
                out.push_str(&input[copied..from]);
                out.push_str(MASK);
                copied = to;
            }
        }
        let list = LIST.get_or_init(|| re(r#"[\[({]\s*["'`]"#));
        let Some(open) = list.find(crate::head(&input[at..])) else {
            continue;
        };
        let (mut item, mut next) = (0, at + open.end() - 1);
        while let Some((from, to, end)) = quoted_span(input, next).filter(|q| q.0 >= copied) {
            if bound.contains(&item) && !value_is_harmless("password", &input[from..to], true) {
                learn(&input[from..to], learned);
                out.push_str(&input[copied..from]);
                out.push_str(MASK);
                copied = to;
            }
            let gap = input[end..]
                .bytes()
                .take_while(|b| b", \n".contains(b))
                .count();
            (item, next) = (item + 1, end + gap.max(1));
            if gap == 0 || !input.is_char_boundary(next) {
                break;
            }
        }
    }
    (copied > 0).then(|| out + &input[copied..])
}

/// `UPDATE users SET password = $1 WHERE id = $2 -- ["x", 7]`: learn the bound values of secret
/// columns.
pub(crate) fn learn_update(input: &str, learned: &mut Vec<String>) {
    static RE: OnceLock<(Regex, Regex)> = OnceLock::new();
    if !UPDATE.iter().any(|w| input.contains(w)) {
        return;
    }
    let (bound, item) = RE.get_or_init(|| {
        (
            re(r#"(\w+)["`\]]?\s*=\s*(?:\$(\d{1,2})|\?|%s)"#),
            re(r#""([^"\\]*)"|'([^'\\]*)'|[^\s,\]]+"#),
        )
    });
    let places = bound.captures_iter(input).enumerate();
    let places = places.filter(|(_, c)| is_secret_key(&c[1])).map(|(i, c)| {
        let place = c.get(2).and_then(|n| n.as_str().parse::<usize>().ok());
        place.map_or(i, |n| n.saturating_sub(1))
    });
    let places: Vec<usize> = places.collect();
    let Some(list) = input.rfind(['[', '(']).filter(|_| !places.is_empty()) else {
        return;
    };
    for (i, c) in item.captures_iter(&input[list + 1..]).enumerate().take(50) {
        let v = c.get(1).or(c.get(2)).map_or("", |m| m.as_str());
        if places.contains(&i) && !value_is_harmless("password", v, true) {
            learn(v, learned);
        }
    }
}
