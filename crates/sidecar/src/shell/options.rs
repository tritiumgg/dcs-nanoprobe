//! The two parameters of a play copy that edit tables of the `mission`
//! member in place: `forcedOptions` and the side of countries
//! (spec/persistence.md, "Forced options and coalitions").
//!
//! Layout, as the Mission Editor writes it (ED-CODE, DCS 2.9.32.30490,
//! `MissionEditor/modules/Options/Data.lua`, `Mission/CoalitionData.lua`,
//! `me_mission.lua`):
//!
//! - `mission.forcedOptions` is a table keyed by the option's name, one key
//!   for each option the author forced (`labels`, `externalViews`, ...). A
//!   value is a boolean, a number or a string; a few options hold a table.
//! - `mission.coalitions` holds three lists of DCS country numbers, `red`,
//!   `blue` and `neutrals`, each `[n] = <number>`.
//! - `mission.coalition.<side>.country` for `red`, `blue` and `neutrals` is
//!   a list `[n] = { id = <number>, name = ..., <category> = ... }`: the
//!   countries that hold placed units, with those units.
//!
//! A list entry moves as the bytes the file holds, renumbered, so a
//! country's units keep every byte of the operator's file. A list is
//! an array: its keys count from 1 with no gap, as `ipairs` reads it.

use std::ops::Range;

use nanoprobe_transport::codec::Lv;

use super::lua::{self, Doc, Edit, Key, Node};

/// A coalition a country is set to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// `red`.
    Red,
    /// `blue`.
    Blue,
    /// `neutrals`.
    Neutral,
}

impl Side {
    /// Every side, in the order the build reads them.
    pub const ALL: [Side; 3] = [Side::Red, Side::Blue, Side::Neutral];

    /// The name the API stores.
    pub fn name(self) -> &'static str {
        match self {
            Side::Red => "red",
            Side::Blue => "blue",
            Side::Neutral => "neutral",
        }
    }

    /// The side the API name `name` gives.
    pub fn of(name: &str) -> Option<Side> {
        match name {
            "red" => Some(Side::Red),
            "blue" => Some(Side::Blue),
            "neutral" => Some(Side::Neutral),
            _ => None,
        }
    }

    /// The key of the side in `coalitions` and in `coalition`.
    fn key(self) -> &'static str {
        match self {
            Side::Red => "red",
            Side::Blue => "blue",
            Side::Neutral => "neutrals",
        }
    }
}

/// The longest option key, bytes.
pub const FORCED_KEY_MAX: usize = 64;

/// The most options one play copy forces.
pub const FORCED_MAX: usize = 64;

/// Whether `k` can name an option (spec/persistence.md, "Forced options and
/// coalitions").
pub fn is_forced_key(k: &str) -> bool {
    (1..=FORCED_KEY_MAX).contains(&k.len())
        && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn number_of(src: &[u8], n: &Node) -> Option<f64> {
    match lua::scalar_value(src, n)? {
        Lv::Number(v) => Some(v),
        _ => None,
    }
}

/// The text of a scalar option value.
fn scalar_text(v: &Lv) -> Result<String, String> {
    match v {
        Lv::Bool(_) | Lv::Number(_) | Lv::String(_) => lua::write(v, 0),
        _ => Err("a forced option is a boolean, a number or a string".into()),
    }
}

/// The depth, in tabs, of the line that holds `pos`.
fn line_indent(src: &[u8], pos: usize) -> Vec<u8> {
    let start = src[..pos]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    src[start..]
        .iter()
        .take_while(|&&b| b == b' ' || b == b'\t')
        .copied()
        .collect()
}

/// Where the text after a value ends: the comma, a line comment and the
/// line break.
struct Trail {
    comma: bool,
    /// After the comma and the comment, before the line break.
    line_end: usize,
    /// After the line break, when the value ends its line.
    end: usize,
    newline: bool,
}

fn trail(src: &[u8], value_end: usize) -> Trail {
    let blank = |p: &mut usize| {
        while src.get(*p).is_some_and(|&b| b == b' ' || b == b'\t') {
            *p += 1;
        }
    };
    let mut p = value_end;
    blank(&mut p);
    let comma = matches!(src.get(p), Some(b',' | b';'));
    if comma {
        p += 1;
    }
    let after_comma = p;
    blank(&mut p);
    if src[p..].starts_with(b"--") && !src[p..].starts_with(b"--[") {
        while src.get(p).is_some_and(|&b| b != b'\n' && b != b'\r') {
            p += 1;
        }
    } else {
        p = after_comma;
    }
    let line_end = p;
    let mut q = p;
    if src.get(q) == Some(&b'\r') {
        q += 1;
    }
    let newline = src.get(q) == Some(&b'\n');
    if newline {
        q += 1;
    }
    Trail {
        comma,
        line_end,
        end: if newline { q } else { line_end },
        newline,
    }
}

/// Add fields to the end of table `table`: `lines` are whole fields, each
/// without its indent or comma.
fn append_fields(src: &[u8], table: &Node, lines: &[String]) -> Result<Vec<Edit>, String> {
    if lines.is_empty() {
        return Ok(Vec::new());
    }
    let close = table.span.end - 1;
    let mut indent = line_indent(src, close);
    let own_line = src[..close]
        .iter()
        .rev()
        .take_while(|&&b| b != b'\n')
        .all(|&b| b == b' ' || b == b'\t');
    if !own_line {
        indent = line_indent(src, table.span.start);
    }
    let mut inner = indent.clone();
    inner.push(b'\t');
    let inner = String::from_utf8_lossy(&inner).into_owned();
    let outer = String::from_utf8_lossy(&indent).into_owned();
    let body: String = lines.iter().map(|l| format!("{inner}{l},\n")).collect();
    match table.fields.last() {
        None => Ok(vec![Edit {
            span: table.span.clone(),
            text: format!("{{\n{body}{outer}}}").into_bytes(),
        }]),
        Some((_, last)) => {
            let t = trail(src, last.span.end);
            let mut edits = Vec::new();
            if !t.comma {
                edits.push(Edit {
                    span: last.span.end..last.span.end,
                    text: b",".to_vec(),
                });
            }
            // After the line that holds the last field.
            let (at, text) = if t.newline {
                (t.end, body)
            } else {
                (
                    t.line_end,
                    format!("\n{body}").trim_end_matches('\n').to_owned(),
                )
            };
            edits.push(Edit {
                span: at..at,
                text: text.into_bytes(),
            });
            Ok(edits)
        }
    }
}

/// The edits that set `forced` in the `forcedOptions` of `mission`: each key
/// given replaces the source's value for it, the others stay.
pub fn forced_edits(src: &[u8], doc: &Doc, forced: &[(String, Lv)]) -> Result<Vec<Edit>, String> {
    if forced.is_empty() {
        return Ok(Vec::new());
    }
    if forced.len() > FORCED_MAX {
        return Err(format!("at most {FORCED_MAX} forced options"));
    }
    let mut texts = Vec::new();
    for (k, v) in forced {
        if !is_forced_key(k) {
            return Err(format!("{k:?} is not an option key"));
        }
        if texts.iter().any(|(n, _): &(&String, String)| n == &k) {
            return Err(format!("option {k:?} is named twice"));
        }
        texts.push((k, scalar_text(v).map_err(|e| format!("option {k:?}: {e}"))?));
    }
    let Some(node) = doc.root.get(&Key::s("forcedOptions")) else {
        // A mission with none gets the table, before the first field.
        let lines: Vec<String> = texts
            .iter()
            .map(|(k, t)| format!("[\"{k}\"] = {t}"))
            .collect();
        let body: String = lines.iter().map(|l| format!("\t\t{l},\n")).collect();
        return Ok(vec![Edit {
            span: doc.root.span.start + 1..doc.root.span.start + 1,
            text: format!("\n\t[\"forcedOptions\"] = \n\t{{\n{body}\t}},").into_bytes(),
        }]);
    };
    if !node.table {
        return Err("`mission` has a forcedOptions that is not a table".into());
    }
    let mut edits = Vec::new();
    let mut new = Vec::new();
    for (k, text) in texts {
        match node.get(&Key::s(k)) {
            Some(old) => edits.push(Edit {
                span: old.span.clone(),
                text: text.into_bytes(),
            }),
            None => new.push(format!("[\"{k}\"] = {text}")),
        }
    }
    edits.extend(append_fields(src, node, &new)?);
    Ok(edits)
}

/// A list entry `[n] = <value>` and where its text sits.
struct Entry {
    /// Start of the entry's text: its line when only blanks come before.
    start: usize,
    /// The `[`.
    open: usize,
    /// The digits of the key.
    key: Range<usize>,
    /// After the `]`.
    after_key: usize,
    /// End of the value.
    value_end: usize,
    trail: Trail,
}

fn entry_of(src: &[u8], node: &Node) -> Result<Entry, String> {
    let bad = || "a list entry the build cannot move: its key is not `[n] =`".to_owned();
    let mut i = node.span.start;
    let skip_back = |i: &mut usize| {
        while *i > 0 && src[*i - 1].is_ascii_whitespace() {
            *i -= 1;
        }
    };
    skip_back(&mut i);
    if i == 0 || src[i - 1] != b'=' {
        return Err(bad());
    }
    i -= 1;
    skip_back(&mut i);
    if i == 0 || src[i - 1] != b']' {
        return Err(bad());
    }
    let after_key = i;
    i -= 1;
    skip_back(&mut i);
    let key_end = i;
    while i > 0 && (src[i - 1].is_ascii_digit()) {
        i -= 1;
    }
    let key_start = i;
    skip_back(&mut i);
    if key_start == key_end || i == 0 || src[i - 1] != b'[' {
        return Err(bad());
    }
    let open = i - 1;
    let line = src[..open]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |p| p + 1);
    let start = if src[line..open].iter().all(|&b| b == b' ' || b == b'\t') {
        line
    } else {
        open
    };
    Ok(Entry {
        start,
        open,
        key: key_start..key_end,
        after_key,
        value_end: node.span.end,
        trail: trail(src, node.span.end),
    })
}

/// The text of `e` as entry number `key`, a whole line with its comma.
fn moved_text(src: &[u8], e: &Entry, key: usize) -> Vec<u8> {
    let mut out = src[e.start..e.open].to_vec();
    out.extend_from_slice(format!("[{key}]").as_bytes());
    out.extend_from_slice(&src[e.after_key..e.value_end]);
    if !e.trail.comma {
        out.push(b',');
    }
    let mut tail = src[e.value_end..e.trail.line_end].to_vec();
    // `-- end of [3]` names the entry.
    let old = format!("[{}]", String::from_utf8_lossy(&src[e.key.clone()]));
    let tail_text = String::from_utf8_lossy(&tail).replace(&old, &format!("[{key}]"));
    tail = tail_text.into_bytes();
    out.extend_from_slice(&tail);
    out.push(b'\n');
    out
}

/// What happens to the entries of one list.
#[derive(Default)]
struct Change {
    /// Positions in the list's fields.
    removed: Vec<usize>,
    /// Entries that join the list, from any list of the member.
    added: Vec<Entry>,
}

/// The edits that remove `change.removed` from `list`, number what stays
/// from 1 and append `change.added`.
fn list_edits(src: &[u8], list: &Node, change: &Change) -> Result<Vec<Edit>, String> {
    let mut edits = Vec::new();
    let mut entries = Vec::new();
    for (_, node) in &list.fields {
        entries.push(entry_of(src, node)?);
    }
    let mut kept = 0usize;
    let mut last_kept: Option<&Entry> = None;
    for (i, e) in entries.iter().enumerate() {
        if change.removed.contains(&i) {
            edits.push(Edit {
                span: e.start..e.trail.end,
                text: Vec::new(),
            });
            continue;
        }
        kept += 1;
        let want = kept.to_string();
        if src[e.key.clone()] != *want.as_bytes() {
            edits.push(Edit {
                span: e.key.clone(),
                text: want.into_bytes(),
            });
        }
        last_kept = Some(e);
    }
    if change.added.is_empty() {
        return Ok(edits);
    }
    let mut text = Vec::new();
    for (i, e) in change.added.iter().enumerate() {
        text.extend_from_slice(&moved_text(src, e, kept + 1 + i));
    }
    if list.fields.is_empty() {
        let indent = line_indent(src, list.span.start);
        let mut out = b"{\n".to_vec();
        out.extend_from_slice(&text);
        out.extend_from_slice(&indent);
        out.push(b'}');
        edits.push(Edit {
            span: list.span.clone(),
            text: out,
        });
        return Ok(edits);
    }
    match last_kept {
        Some(e) => {
            if !e.trail.comma {
                edits.push(Edit {
                    span: e.value_end..e.value_end,
                    text: b",".to_vec(),
                });
            }
            if !e.trail.newline {
                text.insert(0, b'\n');
                edits.push(Edit {
                    span: e.trail.line_end..e.trail.line_end,
                    text,
                });
            } else {
                edits.push(Edit {
                    span: e.trail.end..e.trail.end,
                    text,
                });
            }
        }
        None => {
            // Every entry goes: the new ones take the first one's place.
            let at = entries[0].start;
            edits.push(Edit { span: at..at, text });
        }
    }
    Ok(edits)
}

/// The side whose `coalitions` list holds country `n`: the check that `n`
/// is a DCS country the file knows (ED-CODE: `CoalitionData.loadCoalitions`
/// puts every country of the game into one of the three lists, so a file the
/// editor saved lists all of them).
pub fn side_of(src: &[u8], doc: &Doc, n: u32) -> Option<Side> {
    let lists = doc.root.get(&Key::s("coalitions"))?;
    Side::ALL.into_iter().find(|s| {
        lists.get(&Key::s(s.key())).is_some_and(|l| {
            l.fields
                .iter()
                .any(|(_, v)| number_of(src, v) == Some(f64::from(n)))
        })
    })
}

/// The edits that set the side of each country in `moves`: its number
/// moves between the lists of `coalitions`, and its entry, with the units
/// in it, between the lists of `coalition.<side>.country`. A country that
/// is on its side already stays.
pub fn coalition_edits(src: &[u8], doc: &Doc, moves: &[(u32, Side)]) -> Result<Vec<Edit>, String> {
    if moves.is_empty() {
        return Ok(Vec::new());
    }
    let lists = doc
        .root
        .get(&Key::s("coalitions"))
        .filter(|n| n.table)
        .ok_or("`mission` has no coalitions table")?;
    let mut numbers: [Change; 3] = Default::default();
    let mut countries: [Change; 3] = Default::default();
    let idx = |s: Side| Side::ALL.iter().position(|x| *x == s).expect("a side");
    for &(n, target) in moves {
        let Some(from) = side_of(src, doc, n) else {
            return Err(format!(
                "country {n} is not a DCS country: it is in none of the file's `coalitions` lists"
            ));
        };
        if from != target {
            let list = lists
                .get(&Key::s(from.key()))
                .expect("a side that holds the number");
            let at = list
                .fields
                .iter()
                .position(|(_, v)| number_of(src, v) == Some(f64::from(n)))
                .expect("held");
            numbers[idx(from)].removed.push(at);
            lists
                .get(&Key::s(target.key()))
                .filter(|l| l.table)
                .ok_or_else(|| format!("`mission` has no coalitions.{} list", target.key()))?;
            numbers[idx(target)]
                .added
                .push(entry_of(src, &list.fields[at].1)?);
        }
        // The entry of the country, wherever the file holds it.
        let Some(coalition) = doc.root.get(&Key::s("coalition")) else {
            continue;
        };
        for side in Side::ALL {
            if side == target {
                continue;
            }
            let Some(list) = coalition
                .get(&Key::s(side.key()))
                .and_then(|c| c.get(&Key::s("country")))
                .filter(|l| l.table)
            else {
                continue;
            };
            let Some(at) = list.fields.iter().position(|(_, c)| {
                c.get(&Key::s("id"))
                    .and_then(|v| number_of(src, v))
                    .is_some_and(|v| v == f64::from(n))
            }) else {
                continue;
            };
            let target_has = coalition
                .get(&Key::s(target.key()))
                .and_then(|c| c.get(&Key::s("country")))
                .filter(|l| l.table);
            if target_has.is_none() {
                return Err(format!(
                    "`mission` has no coalition.{}.country list",
                    target.key()
                ));
            }
            countries[idx(side)].removed.push(at);
            countries[idx(target)]
                .added
                .push(entry_of(src, &list.fields[at].1)?);
        }
    }
    let mut edits = Vec::new();
    for side in Side::ALL {
        let i = idx(side);
        let change = &numbers[i];
        if !change.removed.is_empty() || !change.added.is_empty() {
            let list = lists
                .get(&Key::s(side.key()))
                .ok_or_else(|| format!("`mission` has no coalitions.{} list", side.key()))?;
            edits.extend(list_edits(src, list, change)?);
        }
        let change = &countries[i];
        if !change.removed.is_empty() || !change.added.is_empty() {
            let list = doc
                .root
                .get(&Key::s("coalition"))
                .and_then(|c| c.get(&Key::s(side.key())))
                .and_then(|c| c.get(&Key::s("country")))
                .ok_or_else(|| format!("`mission` has no coalition.{}.country list", side.key()))?;
            edits.extend(list_edits(src, list, change)?);
        }
    }
    Ok(edits)
}
