//! The play copy build (spec/persistence.md, "The campaign's mission"): a
//! copy of the source `.miz`, the operator's file or the campaign's last
//! good copy, with only the values the campaign sets changed: the date and
//! start time, the weather, the briefing, `forcedOptions`, the side of
//! countries, the campaign's files, and the dynamic-spawn flags of airports
//! in the `warehouses` member. Every other member, and every other byte of
//! the two members it edits, is the source's.
//!
//! A `.miz` is a zip of Lua source files (ED-CODE: `me_mission.lua`). The
//! keys it edits are the ones the Mission Editor saves (ED-CODE: the
//! committed templates): `mission.date` (`Day`, `Month`, `Year`),
//! `mission.start_time` (seconds after midnight), `mission.weather`,
//! `mission.forcedOptions`, `mission.coalitions` and
//! `mission.coalition.<side>.country` (`options`), and
//! `warehouses.airports[<id>]` `dynamicSpawn` and `allowHotStart`, and
//! `unlimitedAircrafts` false for an airport whose dynamic spawn is on.
//!
//! `copy` writes a play copy to disk, and `check_file` and `build` run the
//! checks of the last good copy.

pub mod content;
pub mod copy;
pub mod lua;
pub mod media;
pub mod options;
pub mod weather;

pub use options::Side;

use std::io::{Cursor, Read, Write};

use nanoprobe_transport::codec::Lv;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use lua::{Edit, Key};

/// The largest template, and the largest member read from one, in bytes.
pub const TEMPLATE_MAX: usize = 16 * 1024 * 1024;

/// The members every template must hold.
pub const REQUIRED: [&str; 3] = ["mission", "warehouses", "theatre"];

/// The mission's date and start time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    /// Year, such as 2016.
    pub year: i32,
    /// 1 to 12.
    pub month: u32,
    /// 1 to 31.
    pub day: u32,
    /// Seconds after midnight, below 86,400.
    pub seconds: u32,
}

impl Start {
    /// The start at `ms` milliseconds since the Unix epoch, in UTC.
    pub fn from_unix_ms(ms: i64) -> Start {
        let secs = ms.div_euclid(1000);
        let days = secs.div_euclid(86_400);
        let seconds = u32::try_from(secs.rem_euclid(86_400)).expect("below a day");
        let (year, month, day) = civil(days);
        Start {
            year,
            month,
            day,
            seconds,
        }
    }

    /// Milliseconds since the Unix epoch, in UTC; saturates at the ends of
    /// `i64`.
    pub fn unix_ms(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
            .saturating_mul(86_400)
            .saturating_add(i64::from(self.seconds))
            .saturating_mul(1000)
    }
}

/// Days since 1970-01-01 to a civil date (H. Hinnant's algorithm).
fn civil(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (
        i32::try_from(y).unwrap_or(i32::MAX),
        u32::try_from(m).expect("1 to 12"),
        u32::try_from(d).expect("1 to 31"),
    )
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The dynamic-spawn flags of one airport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DynamicSpawn {
    /// The airport's key in the `warehouses` member's `airports` (that it
    /// equals DCS `Airbase:getID()` is UNVERIFIED).
    pub airbase: u64,
    /// `dynamicSpawn`. When true the shell also writes `unlimitedAircrafts`
    /// false.
    pub enabled: bool,
    /// `allowHotStart`.
    pub hot_start: bool,
}

/// What a shell changes in its template.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Runtime {
    /// The date and start time; `None` keeps the template's.
    pub start: Option<Start>,
    /// The whole DCS weather table; `None` keeps the template's.
    pub weather: Option<Lv>,
    /// Typed weather merged over the template's; never set with `weather`.
    pub conditions: Option<weather::WeatherSet>,
    /// Airports whose flags are set; the others keep the template's.
    pub dynamic: Vec<DynamicSpawn>,
    /// Briefing text.
    pub briefing: content::Briefing,
    /// Briefing images, blue, red, neutral and the coalition selection
    /// screen; `None` keeps the template's.
    pub images: content::Images,
    /// The campaign's files.
    pub files: Vec<content::File>,
    /// `forcedOptions`: each key replaces the source's value, the others
    /// stay. A value is a boolean, a number or a string.
    pub forced: Vec<(String, Lv)>,
    /// The side of countries, by DCS country number; a country not named
    /// keeps the source's.
    pub coalitions: Vec<(u32, Side)>,
}

/// The members of a `.miz`, in file order, with their bytes.
pub fn members(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if bytes.len() > TEMPLATE_MAX {
        return Err(format!("a template is at most {TEMPLATE_MAX} bytes"));
    }
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("not a .miz: {e}"))?;
    let mut out = Vec::new();
    let mut total = 0usize;
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| format!("not a .miz: {e}"))?;
        if file.is_dir() {
            continue;
        }
        let name = file
            .name()
            .map_err(|e| format!("not a .miz: {e}"))?
            .into_owned();
        let mut data = Vec::new();
        // Bound what a small zip may inflate to.
        file.take(TEMPLATE_MAX as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| format!("not a .miz: {name}: {e}"))?;
        total += data.len();
        if data.len() > TEMPLATE_MAX || total > 4 * TEMPLATE_MAX {
            return Err(format!("{name}: inflates past the template limit"));
        }
        if out.iter().any(|(n, _): &(String, Vec<u8>)| *n == name) {
            return Err(format!("not a .miz: two members named {name}"));
        }
        out.push((name, data));
    }
    Ok(out)
}

fn member<'a>(m: &'a [(String, Vec<u8>)], name: &str) -> Result<&'a [u8], String> {
    m.iter()
        .find(|(n, _)| n == name)
        .map(|(_, d)| d.as_slice())
        .ok_or_else(|| format!("the template has no `{name}` member"))
}

/// The theater a `.miz` names in its `theatre` member.
pub fn theatre(bytes: &[u8]) -> Result<String, String> {
    let m = members(bytes)?;
    theatre_of(&m)
}

fn theatre_of(m: &[(String, Vec<u8>)]) -> Result<String, String> {
    let t = member(m, "theatre")?;
    let t = std::str::from_utf8(t).map_err(|_| "`theatre` is not UTF-8".to_owned())?;
    Ok(t.trim().to_owned())
}

/// The checks of the last good copy that need the file alone
/// (spec/persistence.md, "The last good copy"): at most 16 MiB, a `.miz`
/// whose `mission` and `warehouses` parse with the members the build changes,
/// a `theatre`, and no group, unit or static named as a platform name.
/// Returns the file's theater. The error is the failed check, such as
/// `has no theatre`, to follow the file's name in a message.
pub fn check_file(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > TEMPLATE_MAX {
        return Err(format!(
            "must be at most 16 MiB (it is {} bytes)",
            bytes.len()
        ));
    }
    let parse = |e: String| format!("does not parse: {e}");
    let m = members(bytes).map_err(parse)?;
    let theatre = match member(&m, "theatre") {
        Ok(t) => std::str::from_utf8(t)
            .map(|t| t.trim().to_owned())
            .map_err(|_| "has no theatre: `theatre` is not UTF-8".to_owned())?,
        Err(_) => return Err("has no theatre".into()),
    };
    if theatre.is_empty() {
        return Err("has no theatre".into());
    }
    let mission = member(&m, "mission").map_err(parse)?;
    let warehouses = member(&m, "warehouses").map_err(parse)?;
    let doc = parse_named(mission, "mission").map_err(parse)?;
    edit_mission(mission, &Runtime::default(), Vec::new()).map_err(parse)?;
    edit_warehouses(warehouses, &[]).map_err(parse)?;
    let mut names = Vec::new();
    if let Some(c) = doc.root.get(&Key::s("coalition")) {
        collect_names(mission, c, &mut names);
    }
    if let Some(n) = names.iter().find(|n| crate::ids::parse(n).is_some()) {
        return Err(format!("places the platform name {n:?}"));
    }
    Ok(theatre)
}

/// Check that `bytes` is a source the build can use for `theater`: the
/// file checks and a `theatre` that names `theater`.
pub fn check(bytes: &[u8], theater: &str) -> Result<(), String> {
    let t = check_file(bytes)?;
    if t != theater {
        return Err(format!("is for theater {t:?}, not {theater:?}"));
    }
    Ok(())
}

/// Build a play copy from `source` for the campaign's `theater`: the checks
/// of the last good copy, then the source with `rt` applied. The error is
/// the failed check, which names a parameter that no longer applies
/// (an airport, a briefing image, a country) as it names a file fault.
pub fn build(source: &[u8], theater: &str, rt: &Runtime) -> Result<Vec<u8>, String> {
    check(source, theater)?;
    write(source, rt)
}

/// The date and start time a `.miz` holds.
pub fn start_of(bytes: &[u8]) -> Result<Start, String> {
    let m = members(bytes)?;
    let src = member(&m, "mission")?;
    let d = parse_named(src, "mission")?;
    let num = |path: &[Key]| -> Result<i64, String> {
        match d.root.at(path).and_then(|n| lua::scalar_value(src, n)) {
            Some(Lv::Number(n)) if n.fract() == 0.0 => Ok(n as i64),
            _ => Err(format!("`mission` has no whole number at {}", show(path))),
        }
    };
    let date = |k: &str| [Key::s("date"), Key::s(k)];
    let start = Start {
        year: i32::try_from(num(&date("Year"))?).map_err(|e| e.to_string())?,
        month: u32::try_from(num(&date("Month"))?).map_err(|e| e.to_string())?,
        day: u32::try_from(num(&date("Day"))?).map_err(|e| e.to_string())?,
        seconds: u32::try_from(num(&[Key::s("start_time")])?).map_err(|e| e.to_string())?,
    };
    if start.seconds >= 86_400 || !(1..=12).contains(&start.month) || !(1..=31).contains(&start.day)
    {
        return Err(format!("not a mission start: {start:?}"));
    }
    Ok(start)
}

/// Write a shell from `template`.
pub fn write(template: &[u8], rt: &Runtime) -> Result<Vec<u8>, String> {
    let mut m = members(template)?;
    for name in REQUIRED {
        member(&m, name)?;
    }
    let src = member(&m, "mission")?.to_vec();
    let doc = parse_named(&src, "mission")?;
    let plan = content::plan(&m, &src, &doc, &rt.briefing, &rt.images, &rt.files)?;
    let mission = edit_mission(&src, rt, plan.mission)?;
    let warehouses = edit_warehouses(member(&m, "warehouses")?, &rt.dynamic)?;
    for (name, data) in &mut m {
        match name.as_str() {
            "mission" => *data = mission.clone(),
            "warehouses" => *data = warehouses.clone(),
            _ => {}
        }
    }
    // Members the content replaces, and new ones after the template's.
    for (name, data) in plan.members {
        match m.iter_mut().find(|(n, _)| *n == name) {
            Some((_, d)) => *d = data,
            None => m.push((name, data)),
        }
    }
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, data) in &m {
        w.start_file(name.as_str(), options)
            .map_err(|e| e.to_string())?;
        w.write_all(data).map_err(|e| e.to_string())?;
    }
    Ok(w.finish().map_err(|e| e.to_string())?.into_inner())
}

fn parse_named(src: &[u8], name: &str) -> Result<lua::Doc, String> {
    let d = lua::parse(src).map_err(|e| format!("`{name}`: {e}"))?;
    if d.name != name || !d.root.table {
        return Err(format!("`{name}` does not assign a table to `{name}`"));
    }
    Ok(d)
}

fn edit_mission(src: &[u8], rt: &Runtime, content: Vec<Edit>) -> Result<Vec<u8>, String> {
    let d = parse_named(src, "mission")?;
    let scalar = |path: &[Key]| -> Result<std::ops::Range<usize>, String> {
        match d.root.at(path) {
            Some(n) if !n.table => Ok(n.span.clone()),
            _ => Err(format!("`mission` has no value at {}", show(path))),
        }
    };
    let date = |k: &str| [Key::s("date"), Key::s(k)];
    let spans = [
        scalar(&date("Day"))?,
        scalar(&date("Month"))?,
        scalar(&date("Year"))?,
        scalar(&[Key::s("start_time")])?,
    ];
    let weather = match d.root.get(&Key::s("weather")) {
        Some(n) if n.table => n.span.clone(),
        _ => return Err("`mission` has no weather table".into()),
    };
    let mut edits = content;
    edits.extend(options::forced_edits(src, &d, &rt.forced)?);
    edits.extend(options::coalition_edits(src, &d, &rt.coalitions)?);
    if let Some(s) = rt.start {
        if s.seconds >= 86_400 || !(1..=12).contains(&s.month) || !(1..=31).contains(&s.day) {
            return Err(format!("not a mission start: {s:?}"));
        }
        let values = [
            i64::from(s.day),
            i64::from(s.month),
            i64::from(s.year),
            i64::from(s.seconds),
        ];
        for (span, v) in spans.into_iter().zip(values) {
            edits.push(Edit {
                span,
                text: v.to_string().into_bytes(),
            });
        }
    }
    let merged = match (&rt.weather, &rt.conditions) {
        (Some(_), Some(_)) => {
            return Err("a whole weather table and typed weather are both set".into());
        }
        (Some(w), None) => {
            if !matches!(w, Lv::Table(_)) {
                return Err("the weather is not a table".into());
            }
            weather::check_whole(w)?;
            Some(w.clone())
        }
        (None, Some(set)) if !set.is_empty() => {
            let node = d.root.get(&Key::s("weather")).expect("checked above");
            let current = lua::value(src, node)
                .ok_or("the template's weather holds a value the writer cannot read")?;
            Some(set.merge(&current)?)
        }
        _ => None,
    };
    if let Some(w) = &merged {
        let text = lua::write(w, 1)?;
        edits.push(Edit {
            span: weather,
            text: text.trim_start_matches(['\n', '\t']).as_bytes().to_vec(),
        });
    }
    lua::apply(src, edits)
}

fn edit_warehouses(src: &[u8], dynamic: &[DynamicSpawn]) -> Result<Vec<u8>, String> {
    let d = parse_named(src, "warehouses")?;
    let Some(airports) = d.root.get(&Key::s("airports")).filter(|n| n.table) else {
        return Err("`warehouses` has no airports table".into());
    };
    let mut edits = Vec::new();
    let mut seen = Vec::new();
    for f in dynamic {
        if seen.contains(&f.airbase) {
            return Err(format!("airport {} is named twice", f.airbase));
        }
        seen.push(f.airbase);
        let Some(a) = airports
            .get(&Key::Num(f.airbase as f64))
            .filter(|n| n.table)
        else {
            return Err(format!("`warehouses` has no airport {}", f.airbase));
        };
        // Inserted fields go on their own line, one tab deeper than the
        // line that opens the airport's table.
        let line_start = src[..a.span.start]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let indent: String = src[line_start..a.span.start]
            .iter()
            .take_while(|&&b| b == b'\t' || b == b' ')
            .map(|&b| b as char)
            .collect();
        // An enabled airport's aircraft are limited, so the stock the
        // controller sets is what dynamic spawn offers: an unlimited airport
        // lists no aircraft in the file (ED-CODE, me_mission.lua
        // `unloadAirportsEquipment`) and ignores a set (LIVE, E6). A disabled
        // airport keeps the template's flag.
        let mut keys = vec![("dynamicSpawn", f.enabled), ("allowHotStart", f.hot_start)];
        if f.enabled {
            keys.push(("unlimitedAircrafts", false));
        }
        for (key, v) in keys {
            let text = if v { "true" } else { "false" };
            match a.get(&Key::s(key)) {
                Some(n) if !n.table => edits.push(Edit {
                    span: n.span.clone(),
                    text: text.as_bytes().to_vec(),
                }),
                Some(_) => return Err(format!("airport {}: `{key}` is a table", f.airbase)),
                None => edits.push(Edit {
                    span: a.span.start + 1..a.span.start + 1,
                    text: format!("\n{indent}\t[\"{key}\"] = {text},").into_bytes(),
                }),
            }
        }
        // A limited airport needs an aircraft table to hold the stock: one
        // without it gets an empty table, and an existing table is kept as
        // it is.
        if f.enabled && a.get(&Key::s("aircrafts")).is_none() {
            edits.push(Edit {
                span: a.span.start + 1..a.span.start + 1,
                text: format!("\n{indent}\t[\"aircrafts\"] = {{}},").into_bytes(),
            });
        }
    }
    lua::apply(src, edits)
}

fn show(path: &[Key]) -> String {
    path.iter()
        .map(|k| match k {
            Key::Str(s) => String::from_utf8_lossy(s).into_owned(),
            Key::Num(n) => n.to_string(),
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// The longest theater name a template file may carry, bytes.
pub const THEATER_MAX: usize = 64;

/// Whether `theater` can name a shared template `<theater>.miz`
/// (spec/config.md): 1 to [`THEATER_MAX`] bytes of `A`-`Z`, `a`-`z`, `0`-`9`,
/// `_` and `-`.
pub fn is_theater_name(theater: &str) -> bool {
    !theater.is_empty()
        && theater.len() <= THEATER_MAX
        && theater
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

/// Every `name` in the `coalition` table of a template's `mission`: the
/// names of the groups, units and statics the author placed.
pub fn placed_names(bytes: &[u8]) -> Result<Vec<String>, String> {
    let m = members(bytes)?;
    let src = member(&m, "mission")?;
    let d = parse_named(src, "mission")?;
    let Some(c) = d.root.get(&Key::s("coalition")) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    collect_names(src, c, &mut out);
    Ok(out)
}

fn collect_names(src: &[u8], n: &lua::Node, out: &mut Vec<String>) {
    for (k, v) in &n.fields {
        if v.table {
            collect_names(src, v, out);
        } else if *k == Key::s("name")
            && let Some(Lv::String(b)) = lua::scalar_value(src, v)
        {
            out.push(String::from_utf8_lossy(&b).into_owned());
        }
    }
}

/// The airport IDs in a template's `warehouses` member.
pub fn airports(bytes: &[u8]) -> Result<Vec<u64>, String> {
    let m = members(bytes)?;
    let src = member(&m, "warehouses")?;
    let d = parse_named(src, "warehouses")?;
    let Some(a) = d.root.get(&Key::s("airports")).filter(|n| n.table) else {
        return Err("`warehouses` has no airports table".into());
    };
    Ok(a.fields
        .iter()
        .filter_map(|(k, _)| match k {
            Key::Num(n) if *n >= 0.0 && n.fract() == 0.0 => Some(*n as u64),
            _ => None,
        })
        .collect())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_play;
