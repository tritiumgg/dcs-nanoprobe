//! Client slots for a test template: one blue (USA) country with one-plane
//! groups whose unit skill is `Client`, so a player can take each as a slot.
//!
//! The Mission Editor writes a plane group under its country's `plane.group`
//! list, each with a `route` whose first point says how the group starts:
//! `type` `Turning Point` with action `Turning Point` for an air start, and
//! `TakeOffGround` with action `From Ground Area` for a start on the ground
//! at the point (ED-CODE: `MissionEditor/modules/me_mission.lua` and
//! `utils_common.actions` in the hook state, lua/mock/api/hook.txt lines
//! 7782-7800, which list `takeoffGround` and `turningPoint`). The keys of the
//! unit and group tables are the ones the editor saves for a client aircraft
//! (PRIOR, from missions saved by the editor; the live run is what shows DCS
//! loads them, docs/results/2026-12-01-players-in-the-world.md).

/// How a client group starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// In the air at `alt` meters, flying north at `speed`.
    Air,
    /// Parked on the ground at the point.
    Ground,
}

/// One client group of one plane.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// The group's name; its unit is `<name>-1`.
    pub name: String,
    /// The aircraft type, as DCS names it.
    pub r#type: String,
    pub start: Start,
    /// Map place: north and east, in meters.
    pub x: f64,
    pub y: f64,
    /// Meters above sea level: the flight level for `Air`, the ground's
    /// height for `Ground`.
    pub alt: f64,
    /// Meters a second; 0 for `Ground`.
    pub speed: f64,
}

/// The country: USA (2) under blue, as the Caucasus template lists it.
const COUNTRY: (u32, &str) = (2, "USA");

/// The largest `["unitId"]` or `["groupId"]` value in `mission`, or 0.
fn largest_id(mission: &str) -> u32 {
    mission
        .lines()
        .filter_map(|l| {
            let t = l.trim();
            t.strip_prefix("[\"unitId\"] = ")
                .or_else(|| t.strip_prefix("[\"groupId\"] = "))
        })
        .filter_map(|rest| rest.trim_end_matches(',').trim().parse::<u32>().ok())
        .max()
        .unwrap_or(0)
}

/// Add the groups to `mission`. The template's blue coalition must list no
/// country. Returns the changed member and each group's unit ID, which is
/// the slot ID DCS gives the slot (spec/records.md, "Players").
pub fn add(mission: &[u8], groups: &[Group]) -> Result<(Vec<u8>, Vec<u32>), String> {
    let mission = std::str::from_utf8(mission).map_err(|_| "`mission` is not UTF-8".to_owned())?;
    let marker = "[\"name\"] = \"blue\",";
    let lines: Vec<&str> = mission.split_inclusive('\n').collect();
    let at: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(i, l)| {
            l.trim() == marker
                && lines
                    .get(i + 1)
                    .is_some_and(|n| n.trim() == "[\"country\"] = {},")
        })
        .map(|(i, _)| i + 1)
        .collect();
    let [line] = at[..] else {
        return Err(format!(
            "`mission` has {} blue coalitions with an empty country list; one is needed",
            at.len()
        ));
    };
    let eol = if lines[line].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let indent = &lines[line][..lines[line].len() - lines[line].trim_start().len()];
    let mut next = largest_id(mission);
    let mut list = String::new();
    let mut unit_ids = Vec::new();
    for (k, g) in groups.iter().enumerate() {
        next += 1;
        let group_id = next;
        next += 1;
        let unit_id = next;
        unit_ids.push(unit_id);
        let (kind, action, alt_type) = match g.start {
            Start::Air => ("Turning Point", "Turning Point", "BARO"),
            Start::Ground => ("TakeOffGround", "From Ground Area", "RADIO"),
        };
        let (x, y, alt, speed, name) = (g.x, g.y, g.alt, g.speed, &g.name);
        let ty = &g.r#type;
        list.push_str(&format!(
            "[{n}] = {{ [\"modulation\"] = 0, [\"tasks\"] = {{}}, [\"radioSet\"] = false, \
             [\"task\"] = \"CAS\", [\"uncontrolled\"] = false, [\"hidden\"] = false, \
             [\"route\"] = {{ [\"points\"] = {{ [1] = {{ [\"alt\"] = {alt}, [\"action\"] = \"{action}\", \
             [\"alt_type\"] = \"{alt_type}\", [\"speed\"] = {speed}, \
             [\"task\"] = {{ [\"id\"] = \"ComboTask\", [\"params\"] = {{ [\"tasks\"] = {{}} }} }}, \
             [\"type\"] = \"{kind}\", [\"ETA\"] = 0, [\"ETA_locked\"] = true, [\"y\"] = {y}, \
             [\"x\"] = {x}, [\"formation_template\"] = \"\", [\"speed_locked\"] = true }} }} }}, \
             [\"groupId\"] = {group_id}, \
             [\"units\"] = {{ [1] = {{ [\"alt\"] = {alt}, [\"alt_type\"] = \"{alt_type}\", \
             [\"livery_id\"] = \"\", [\"skill\"] = \"Client\", [\"speed\"] = {speed}, \
             [\"type\"] = \"{ty}\", [\"unitId\"] = {unit_id}, [\"psi\"] = 0, \
             [\"onboard_num\"] = \"0{k}{n}\", [\"y\"] = {y}, [\"x\"] = {x}, [\"name\"] = \"{name}-1\", \
             [\"payload\"] = {{ [\"pylons\"] = {{}}, [\"fuel\"] = 600, [\"flare\"] = 0, \
             [\"chaff\"] = 0, [\"gun\"] = 100 }}, [\"heading\"] = 0, \
             [\"callsign\"] = {{ [1] = 1, [2] = {n}, [3] = 1, [\"name\"] = \"Enfield{n}1\" }} }} }}, \
             [\"y\"] = {y}, [\"x\"] = {x}, [\"name\"] = \"{name}\", [\"communication\"] = true, \
             [\"start_time\"] = 0, [\"frequency\"] = 124 }}, ",
            n = k + 1
        ));
    }
    let (cid, cname) = COUNTRY;
    let country = format!(
        "{indent}[\"country\"] = {{ [1] = {{ [\"id\"] = {cid}, [\"name\"] = \"{cname}\", \
         [\"plane\"] = {{ [\"group\"] = {{ {list}}} }} }} }},{eol}"
    );
    let mut out = String::with_capacity(mission.len() + country.len());
    for (i, l) in lines.iter().enumerate() {
        out.push_str(if i == line { &country } else { l });
    }
    Ok((out.into_bytes(), unit_ids))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MISSION: &str = "mission = \n{\n\t[\"coalition\"] = \n\t{\n\t\t[\"blue\"] = \n\t\t{\n\t\t\t[\"name\"] = \"blue\",\n\t\t\t[\"country\"] = {},\n\t\t},\n\t\t[\"red\"] = \n\t\t{\n\t\t\t[\"name\"] = \"red\",\n\t\t\t[\"country\"] = {},\n\t\t},\n\t},\n\t[\"groupId\"] = 7,\n}\n";

    fn groups() -> Vec<Group> {
        vec![
            Group {
                name: "np-air".into(),
                r#type: "TF-51D".into(),
                start: Start::Air,
                x: -280_000.0,
                y: 680_000.0,
                alt: 2000.0,
                speed: 120.0,
            },
            Group {
                name: "np-ground".into(),
                r#type: "TF-51D".into(),
                start: Start::Ground,
                x: -284_000.0,
                y: 683_000.0,
                alt: 45.0,
                speed: 0.0,
            },
        ]
    }

    #[test]
    fn the_groups_go_under_blue_with_new_ids() {
        let (out, ids) = add(MISSION.as_bytes(), &groups()).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(ids, vec![9, 11]);
        assert!(out.contains("[\"name\"] = \"np-air-1\""));
        assert_eq!(out.matches("[\"type\"] = \"TakeOffGround\"").count(), 1);
        // The air slot starts in the air, at its altitude and speed.
        let air_group = &out[..out.find("[\"name\"] = \"np-air\",").unwrap()];
        // From the group's route to its group ID: the route point alone, not
        // the unit table that follows.
        let from_route = &air_group[air_group.rfind("[\"route\"]").unwrap()..];
        let air_route = &from_route[..from_route.find("[\"groupId\"]").unwrap()];
        assert!(air_route.contains("[\"type\"] = \"Turning Point\""));
        assert!(air_route.contains("[\"alt\"] = 2000"));
        assert!(air_route.contains("[\"speed\"] = 120"));
        assert!(out.contains("[\"skill\"] = \"Client\""));
        assert!(out.contains("[\"name\"] = \"red\",\n\t\t\t[\"country\"] = {},"));
        assert_eq!(out.matches("[\"plane\"]").count(), 1);
    }

    #[test]
    fn a_template_with_a_blue_country_is_refused() {
        let (once, _) = add(MISSION.as_bytes(), &groups()).unwrap();
        assert!(add(&once, &groups()).is_err());
    }

    #[test]
    fn the_committed_caucasus_template_takes_the_groups() {
        let t = include_bytes!("../../../tests/fixtures/templates/caucasus.miz");
        let out = crate::miz::generate(
            t,
            &crate::miz::Changes {
                client_groups: groups(),
                ..crate::miz::Changes::default()
            },
        )
        .unwrap();
        let members = crate::miz::read(&out).unwrap();
        let mission = &members.iter().find(|(n, _)| n == "mission").unwrap().1;
        if let Ok(dir) = std::env::var("NP_MIZ_CLIENTS_OUT") {
            std::fs::write(format!("{dir}/mission.lua"), mission).unwrap();
        }
        let text = String::from_utf8(mission.clone()).unwrap();
        assert_eq!(text.matches("[\"skill\"] = \"Client\"").count(), 2);
    }
}
