//! Tests of the play copy build: forced options, coalitions, the checks of
//! the last good copy, and the copies on disk.

use std::cell::RefCell;
use std::io::{Cursor, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::copy::{self, Fs, Os, SaveError};
use super::lua::{self, Key};
use super::*;

const CAUCASUS: &[u8] = include_bytes!("../../../../tests/fixtures/templates/caucasus.miz");

fn s(k: &str) -> Lv {
    Lv::String(k.as_bytes().to_vec())
}

fn get<'a>(m: &'a [(String, Vec<u8>)], name: &str) -> &'a [u8] {
    member(m, name).unwrap()
}

fn zip_of(m: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    let o = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (n, d) in m {
        w.start_file(n.as_str(), o).unwrap();
        w.write_all(d).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// The Caucasus fixture with its `mission` text changed by `f`.
fn with_mission(f: impl Fn(String) -> String) -> Vec<u8> {
    let mut m = members(CAUCASUS).unwrap();
    for (n, d) in &mut m {
        if n == "mission" {
            *d = f(String::from_utf8(d.clone()).unwrap()).into_bytes();
        }
    }
    zip_of(&m)
}

/// A country list in the editor's layout: each country with one group.
fn country_list(countries: &[(u32, &str, &str)]) -> String {
    if countries.is_empty() {
        return "[\"country\"] = {},".into();
    }
    let mut out = String::from("[\"country\"] = \n\t\t\t{\n");
    for (i, (id, name, group)) in countries.iter().enumerate() {
        let n = i + 1;
        out.push_str(&format!(
            "\t\t\t\t[{n}] = \n\t\t\t\t{{\n\t\t\t\t\t[\"id\"] = {id},\n\t\t\t\t\t[\"name\"] = \"{name}\",\n\t\t\t\t\t[\"vehicle\"] = \n\t\t\t\t\t{{\n\t\t\t\t\t\t[\"group\"] = \n\t\t\t\t\t\t{{\n\t\t\t\t\t\t\t[1] = \n\t\t\t\t\t\t\t{{\n\t\t\t\t\t\t\t\t[\"name\"] = \"{group}\",\n\t\t\t\t\t\t\t}}, -- end of [1]\n\t\t\t\t\t\t}}, -- end of [\"group\"]\n\t\t\t\t\t}}, -- end of [\"vehicle\"]\n\t\t\t\t}}, -- end of [{n}]\n"
        ));
    }
    out.push_str("\t\t\t}, -- end of [\"country\"]");
    out
}

/// The fixture with countries placed in each side's `coalition` table.
fn with_countries(
    red: &[(u32, &str, &str)],
    blue: &[(u32, &str, &str)],
    neutral: &[(u32, &str, &str)],
) -> Vec<u8> {
    with_mission(|text| {
        let mut text = text;
        for (side, list) in [("neutrals", neutral), ("blue", blue), ("red", red)] {
            let from = format!("[\"name\"] = \"{side}\",\n\t\t\t[\"country\"] = {{}},");
            assert!(text.contains(&from), "{side}");
            let to = format!("[\"name\"] = \"{side}\",\n\t\t\t{}", country_list(list));
            text = text.replace(&from, &to);
        }
        text
    })
}

fn mission_of(bytes: &[u8]) -> Vec<u8> {
    get(&members(bytes).unwrap(), "mission").to_vec()
}

/// The numbers of `coalitions.<side>`, in list order.
fn side_numbers(bytes: &[u8], side: &str) -> Vec<(f64, f64)> {
    let src = mission_of(bytes);
    let d = lua::parse(&src).unwrap();
    let l = d.root.at(&[Key::s("coalitions"), Key::s(side)]).unwrap();
    l.fields
        .iter()
        .map(|(k, v)| {
            let Key::Num(k) = k else {
                panic!("not a number key")
            };
            let Some(Lv::Number(n)) = lua::scalar_value(&src, v) else {
                panic!("not a number")
            };
            (*k, n)
        })
        .collect()
}

/// The `(key, id)` of the entries of `coalition.<side>.country`.
fn country_ids(bytes: &[u8], side: &str) -> Vec<(f64, f64)> {
    let src = mission_of(bytes);
    let d = lua::parse(&src).unwrap();
    let l = d
        .root
        .at(&[Key::s("coalition"), Key::s(side), Key::s("country")])
        .unwrap();
    l.fields
        .iter()
        .map(|(k, v)| {
            let Key::Num(k) = k else {
                panic!("not a number key")
            };
            let id = v.get(&Key::s("id")).unwrap();
            let Some(Lv::Number(n)) = lua::scalar_value(&src, id) else {
                panic!("not a number")
            };
            (*k, n)
        })
        .collect()
}

fn forced_of(bytes: &[u8]) -> Lv {
    let src = mission_of(bytes);
    let d = lua::parse(&src).unwrap();
    lua::value(&src, d.root.get(&Key::s("forcedOptions")).unwrap()).unwrap()
}

fn build_with(bytes: &[u8], rt: Runtime) -> Result<Vec<u8>, String> {
    build(bytes, "Caucasus", &rt)
}

#[test]
fn forced_options_fill_an_empty_table_and_keep_every_other_member() {
    let out = build_with(
        CAUCASUS,
        Runtime {
            forced: vec![
                ("labels".into(), Lv::Number(2.0)),
                ("externalViews".into(), Lv::Bool(false)),
                ("note".into(), s("a \"quoted\" word")),
            ],
            ..Runtime::default()
        },
    )
    .unwrap();
    assert_eq!(
        forced_of(&out),
        Lv::Table(vec![
            (s("labels"), Lv::Number(2.0)),
            (s("externalViews"), Lv::Bool(false)),
            (s("note"), s("a \"quoted\" word")),
        ])
    );
    let (a, b) = (members(CAUCASUS).unwrap(), members(&out).unwrap());
    for ((na, da), (nb, db)) in a.iter().zip(&b) {
        assert_eq!(na, nb);
        if na != "mission" {
            assert_eq!(da, db, "{na}");
        }
    }
    // The rest of the mission member is the source's, byte for byte.
    let (x, y) = (get(&a, "mission"), get(&b, "mission"));
    let at = String::from_utf8_lossy(x)
        .find("[\"forcedOptions\"] = {},")
        .unwrap();
    assert_eq!(&x[..at], &y[..at]);
    let tail = "[\"forcedOptions\"] = {},".len();
    assert_eq!(&x[at + tail..], &y[y.len() - (x.len() - at - tail)..]);
}

#[test]
fn a_forced_key_replaces_its_value_and_the_others_stay() {
    let src = with_mission(|t| {
        t.replace(
            "[\"forcedOptions\"] = {},",
            "[\"forcedOptions\"] = \n\t{\n\t\t[\"labels\"] = 1,\n\t\t[\"permitCrash\"] = true, -- kept\n\t\t[\"optionsViewExtended\"] = \n\t\t{\n\t\t\t[\"a\"] = 1,\n\t\t},\n\t}, -- end of [\"forcedOptions\"]",
        )
    });
    let out = build_with(
        &src,
        Runtime {
            forced: vec![
                ("labels".into(), Lv::Number(0.0)),
                ("optionsViewExtended".into(), Lv::Bool(false)),
                ("hud".into(), Lv::Bool(true)),
            ],
            ..Runtime::default()
        },
    )
    .unwrap();
    assert_eq!(
        forced_of(&out),
        Lv::Table(vec![
            (s("labels"), Lv::Number(0.0)),
            (s("permitCrash"), Lv::Bool(true)),
            (s("optionsViewExtended"), Lv::Bool(false)),
            (s("hud"), Lv::Bool(true)),
        ])
    );
    let text = String::from_utf8(mission_of(&out)).unwrap();
    assert!(
        text.contains("[\"permitCrash\"] = true, -- kept\n"),
        "{text}"
    );
    assert!(text.contains("[\"hud\"] = true,\n\t}, -- end of [\"forcedOptions\"]"));
}

#[test]
fn a_mission_with_no_forced_table_gets_one() {
    let src = with_mission(|t| t.replace("\t[\"forcedOptions\"] = {},\n", ""));
    assert!(
        !String::from_utf8(mission_of(&src))
            .unwrap()
            .contains("forcedOptions")
    );
    let out = build_with(
        &src,
        Runtime {
            forced: vec![("labels".into(), Lv::Number(1.0))],
            ..Runtime::default()
        },
    )
    .unwrap();
    assert_eq!(
        forced_of(&out),
        Lv::Table(vec![(s("labels"), Lv::Number(1.0))])
    );
}

#[test]
fn forced_options_refuse_what_they_cannot_hold() {
    for (forced, want) in [
        (
            vec![("bad key".to_owned(), Lv::Bool(true))],
            "not an option key",
        ),
        (
            vec![("k".to_owned(), Lv::Table(Vec::new()))],
            "boolean, a number or a string",
        ),
        (
            vec![
                ("k".to_owned(), Lv::Bool(true)),
                ("k".to_owned(), Lv::Bool(false)),
            ],
            "twice",
        ),
    ] {
        let e = write(
            CAUCASUS,
            &Runtime {
                forced,
                ..Runtime::default()
            },
        )
        .unwrap_err();
        assert!(e.contains(want), "{want}: {e}");
    }
}

#[test]
fn a_country_moves_between_the_lists_and_takes_its_units() {
    let src = with_countries(
        &[(0, "Russia", "R1")],
        &[(2, "USA", "B1"), (3, "Turkey", "B2")],
        &[],
    );
    // 2 is in the blue list of `coalitions`, 0 in red.
    let before_blue = side_numbers(&src, "blue");
    assert!(before_blue.iter().any(|(_, n)| *n == 2.0));
    let out = build_with(
        &src,
        Runtime {
            coalitions: vec![(2, Side::Red)],
            ..Runtime::default()
        },
    )
    .unwrap();
    // The number left blue and joined red, which counts from 1 with no gap.
    let blue = side_numbers(&out, "blue");
    assert!(!blue.iter().any(|(_, n)| *n == 2.0));
    assert_eq!(blue.len(), before_blue.len() - 1);
    for (i, (k, _)) in blue.iter().enumerate() {
        assert_eq!(*k, (i + 1) as f64);
    }
    let red = side_numbers(&out, "red");
    assert_eq!(red.last().unwrap().1, 2.0);
    assert_eq!(red.last().unwrap().0, red.len() as f64);
    // Its entry left `coalition.blue.country` for the red list, and the
    // entry still holds its unit.
    assert_eq!(country_ids(&out, "blue"), vec![(1.0, 3.0)]);
    assert_eq!(country_ids(&out, "red"), vec![(1.0, 0.0), (2.0, 2.0)]);
    let text = String::from_utf8(mission_of(&out)).unwrap();
    assert!(text.contains("[\"name\"] = \"B1\""));
    assert!(text.contains("}, -- end of [2]\n"));
    // Nothing else of the mission changed: the moves back give the source.
    let back = build_with(
        &out,
        Runtime {
            coalitions: vec![(2, Side::Blue)],
            ..Runtime::default()
        },
    )
    .unwrap();
    let again = String::from_utf8(mission_of(&back)).unwrap();
    assert!(again.contains("[\"name\"] = \"B1\""));
    assert_eq!(country_ids(&back, "blue").len(), 2);
    assert_eq!(country_ids(&back, "red"), vec![(1.0, 0.0)]);
}

#[test]
fn a_country_on_its_side_changes_no_byte() {
    let src = with_countries(&[(0, "Russia", "R1")], &[(2, "USA", "B1")], &[]);
    let out = write(
        &src,
        &Runtime {
            coalitions: vec![(2, Side::Blue), (0, Side::Red)],
            ..Runtime::default()
        },
    )
    .unwrap();
    assert_eq!(mission_of(&out), mission_of(&src));
}

#[test]
fn a_country_with_no_entry_moves_only_its_number() {
    let src = with_countries(&[(0, "Russia", "R1")], &[], &[]);
    // 80 is in the blue list and has no units.
    let out = write(
        &src,
        &Runtime {
            coalitions: vec![(80, Side::Neutral)],
            ..Runtime::default()
        },
    )
    .unwrap();
    assert!(
        side_numbers(&out, "neutrals")
            .iter()
            .any(|(_, n)| *n == 80.0)
    );
    assert!(!side_numbers(&out, "blue").iter().any(|(_, n)| *n == 80.0));
    assert_eq!(country_ids(&out, "red"), vec![(1.0, 0.0)]);
}

#[test]
fn every_entry_of_a_list_can_leave_and_an_empty_list_can_receive() {
    let src = with_countries(&[], &[(2, "USA", "B1"), (3, "Turkey", "B2")], &[]);
    let out = write(
        &src,
        &Runtime {
            coalitions: vec![(2, Side::Red), (3, Side::Neutral)],
            ..Runtime::default()
        },
    )
    .unwrap();
    assert_eq!(country_ids(&out, "blue"), Vec::<(f64, f64)>::new());
    assert_eq!(country_ids(&out, "red"), vec![(1.0, 2.0)]);
    assert_eq!(country_ids(&out, "neutrals"), vec![(1.0, 3.0)]);
    // The result still parses as the build reads it.
    check_file(&out).unwrap();
    // Both ways at once: each side loses one and gains one.
    let src = with_countries(&[(0, "Russia", "R1")], &[(2, "USA", "B1")], &[]);
    let out = write(
        &src,
        &Runtime {
            coalitions: vec![(0, Side::Blue), (2, Side::Red)],
            ..Runtime::default()
        },
    )
    .unwrap();
    assert_eq!(country_ids(&out, "red"), vec![(1.0, 2.0)]);
    assert_eq!(country_ids(&out, "blue"), vec![(1.0, 0.0)]);
    check_file(&out).unwrap();
}

#[test]
fn a_number_that_is_in_no_list_is_not_a_dcs_country() {
    let e = write(
        CAUCASUS,
        &Runtime {
            coalitions: vec![(9999, Side::Red)],
            ..Runtime::default()
        },
    )
    .unwrap_err();
    assert!(e.contains("country 9999 is not a DCS country"), "{e}");
}

#[test]
fn each_check_of_the_last_good_copy_names_itself() {
    check(CAUCASUS, "Caucasus").unwrap();
    // The size.
    let big = vec![0u8; TEMPLATE_MAX + 1];
    assert!(check_file(&big).unwrap_err().contains("at most"));
    // Not a zip.
    assert!(
        check_file(b"not a zip")
            .unwrap_err()
            .contains("does not parse")
    );
    // A mission that does not parse, a warehouses member that does not.
    let mut m = members(CAUCASUS).unwrap();
    for (n, d) in &mut m {
        if n == "mission" {
            *d = b"mission = {".to_vec();
        }
    }
    assert!(
        check_file(&zip_of(&m))
            .unwrap_err()
            .contains("does not parse")
    );
    let mut m = members(CAUCASUS).unwrap();
    m.retain(|(n, _)| n != "warehouses");
    assert!(
        check_file(&zip_of(&m))
            .unwrap_err()
            .contains("does not parse")
    );
    // No theatre.
    let mut m = members(CAUCASUS).unwrap();
    m.retain(|(n, _)| n != "theatre");
    assert!(
        check_file(&zip_of(&m))
            .unwrap_err()
            .contains("has no theatre")
    );
    // Another theater.
    assert!(check(CAUCASUS, "Syria").unwrap_err().contains("theater"));
    // A platform name, as a group, a unit or a static.
    for name in ["np!jqW1A", "np.jqW1B", "np#jqW1C"] {
        let src = with_countries(&[(0, "Russia", name)], &[], &[]);
        let e = check_file(&src).unwrap_err();
        assert!(e.contains("places the platform name"), "{e}");
        assert!(e.contains(name));
    }
    // A name that only looks like one.
    check_file(&with_countries(&[(0, "Russia", "np!jq")], &[], &[])).unwrap();
}

#[test]
fn each_parameter_that_no_longer_applies_fails_the_build() {
    // An airport the warehouses do not hold.
    let e = build_with(
        CAUCASUS,
        Runtime {
            dynamic: vec![DynamicSpawn {
                airbase: 987_654,
                enabled: true,
                hot_start: false,
            }],
            ..Runtime::default()
        },
    )
    .unwrap_err();
    assert!(e.contains("airport 987654"), "{e}");
    // A briefing image that is neither a campaign file nor in the file.
    let e = build_with(
        CAUCASUS,
        Runtime {
            images: [Some(vec!["nothing.png".to_owned()]), None, None, None],
            ..Runtime::default()
        },
    )
    .unwrap_err();
    assert!(e.contains("briefing image"), "{e}");
    // A country the lists do not hold.
    let e = build_with(
        CAUCASUS,
        Runtime {
            coalitions: vec![(4000, Side::Blue)],
            ..Runtime::default()
        },
    )
    .unwrap_err();
    assert!(e.contains("not a DCS country"), "{e}");
}

/// A file system that refuses what a test names, on the path of a copy.
#[derive(Default)]
struct Refuse {
    /// Copies (`a`, `b`) whose rename fails.
    rename: Vec<u8>,
    /// Whether the temporary file cannot be written.
    write: bool,
    calls: RefCell<Vec<String>>,
}

impl Refuse {
    fn copy_of(path: &Path) -> u8 {
        let parent = path.parent().unwrap().file_name().unwrap();
        parent.to_string_lossy().as_bytes()[0]
    }
}

impl Fs for Refuse {
    fn create_dir_all(&self, dir: &Path) -> std::io::Result<()> {
        Os.create_dir_all(dir)
    }

    fn write_synced(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        if self.write {
            return Err(std::io::Error::other("no space left on device"));
        }
        Os.write_synced(path, bytes)
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.calls
            .borrow_mut()
            .push(format!("rename {}", char::from(Self::copy_of(to))));
        if self.rename.contains(&Self::copy_of(to)) {
            return Err(std::io::Error::other("the file is in use"));
        }
        Os.rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> std::io::Result<()> {
        Os.remove_file(path)
    }
}

#[test]
fn a_play_copy_goes_to_the_copy_the_server_store_does_not_name() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let a = copy::save(&Os, d, "c.miz", None, b"one").unwrap();
    assert_eq!(a.copy, b'a');
    assert_eq!(a.path, d.join(".nanoprobe").join("a").join("c.miz"));
    let b = copy::save(&Os, d, "c.miz", Some(b'a'), b"two").unwrap();
    assert_eq!(b.copy, b'b');
    let again = copy::save(&Os, d, "c.miz", Some(b'b'), b"three").unwrap();
    assert_eq!(again.copy, b'a');
    assert_eq!(std::fs::read(&a.path).unwrap(), b"three");
    assert_eq!(std::fs::read(&b.path).unwrap(), b"two");
    // Nothing is written outside `.nanoprobe/`, and no temporary file stays.
    let top: Vec<_> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(top, vec![std::ffi::OsString::from(".nanoprobe")]);
    for c in ["a", "b"] {
        let names: Vec<_> = std::fs::read_dir(d.join(".nanoprobe").join(c))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("c.miz")]);
    }
}

#[test]
fn a_refused_rename_tries_the_other_copy_and_two_refusals_are_held() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    // The copy the store does not name is refused: the named one is used.
    let fs = Refuse {
        rename: vec![b'b'],
        ..Refuse::default()
    };
    let saved = copy::save(&fs, d, "c.miz", Some(b'a'), b"x").unwrap();
    assert_eq!(saved.copy, b'a');
    assert_eq!(*fs.calls.borrow(), ["rename b", "rename a"]);
    // The temporary file of the refused rename is gone.
    assert!(!d.join(".nanoprobe/b/.c.miz.tmp").exists());
    // Both are refused.
    let fs = Refuse {
        rename: vec![b'a', b'b'],
        ..Refuse::default()
    };
    let e = copy::save(&fs, d, "c.miz", Some(b'a'), b"y").unwrap_err();
    let SaveError::Held(e) = e else {
        panic!("held")
    };
    assert!(e.contains("the file is in use"), "{e}");
    assert_eq!(std::fs::read(d.join(".nanoprobe/a/c.miz")).unwrap(), b"x");
    // A failed write is not a held copy.
    let fs = Refuse {
        write: true,
        ..Refuse::default()
    };
    let e = copy::save(&fs, d, "c.miz", None, b"z").unwrap_err();
    assert!(
        matches!(&e, SaveError::Failed(m) if m.contains("no space left")),
        "{e:?}"
    );
}

#[test]
fn a_name_that_is_not_plain_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "../x.miz",
        "a/b.miz",
        "x.txt",
        ".miz",
        "x\\y.miz",
        "",
        ".x.miz",
        "a:b.miz",
        "caf\u{e9}.miz",
    ] {
        assert!(!copy::is_file_name(name), "{name}");
        assert!(copy::save(&Os, dir.path(), name, None, b"x").is_err());
    }
    assert!(copy::is_file_name("My Mission 1.miz"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn start_clears_the_temporary_files_and_a_delete_keeps_the_held_copy() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    copy::save(&Os, d, "c.miz", None, b"a").unwrap();
    copy::save(&Os, d, "c.miz", Some(b'a'), b"b").unwrap();
    std::fs::write(d.join(".nanoprobe/a/.c.miz.tmp"), b"cut").unwrap();
    std::fs::write(d.join(".nanoprobe/b/.c.miz.tmp"), b"cut").unwrap();
    std::fs::write(d.join("keep.tmp"), b"mine").unwrap();
    copy::clear_temps(d);
    assert!(!d.join(".nanoprobe/a/.c.miz.tmp").exists());
    assert!(!d.join(".nanoprobe/b/.c.miz.tmp").exists());
    assert!(d.join("keep.tmp").exists());
    let failed = copy::remove(&Os, d, "c.miz", Some(b'b'));
    assert!(failed.is_empty());
    assert!(!d.join(".nanoprobe/a/c.miz").exists());
    assert!(d.join(".nanoprobe/b/c.miz").exists());
    // A copy that is already gone is not a failure.
    assert!(copy::remove(&Os, d, "c.miz", Some(b'b')).is_empty());
    assert!(copy::remove(&Os, d, "c.miz", None).is_empty());
    assert!(!d.join(".nanoprobe/b/c.miz").exists());
}

#[test]
fn dcs_paths_and_the_copy_they_name() {
    let p = copy::dcs_path("Z:\\missions\\", b'b', "c.miz");
    assert_eq!(p, "Z:\\missions\\.nanoprobe\\b\\c.miz");
    assert_eq!(copy::copy_of(&p), Some(b'b'));
    let p = copy::dcs_path("/m", b'a', "c.miz");
    assert_eq!(p, "/m/.nanoprobe/a/c.miz");
    assert_eq!(copy::copy_of(&p), Some(b'a'));
    assert_eq!(copy::copy_of("/m/other/a/c.miz"), None);
    assert_eq!(copy::copy_of("/m/.nanoprobe/c/c.miz"), None);
}
