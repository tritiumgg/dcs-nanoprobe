//! The play copy: the checks of the last good copy at `CreateCampaign` and
//! `UpdateMission`, the build, the copy that waits under `copy_held`, and the
//! removal at a delete (spec/persistence.md, "The campaign's mission").

use std::io::Write;
use std::path::Path;

use nanoprobe_proto::errors;
use nanoprobe_proto::v1alpha1::MissionReason;
use nanoprobe_proto::v1alpha1::campaign_service_client::CampaignServiceClient;
use nanoprobe_sidecar::shell::copy::{self, Fs, Os};
use nanoprobe_sidecar::shell::{self, Runtime, Start};
use nanoprobe_sidecar::store::LastGood;
use nanoprobe_transport::codec::Lv;

use super::*;

/// A file system that refuses what a test names.
pub(super) struct Refuse {
    pub(super) rename: bool,
    pub(super) remove: bool,
}

impl Fs for Refuse {
    fn create_dir_all(&self, dir: &Path) -> std::io::Result<()> {
        Os.create_dir_all(dir)
    }

    fn write_synced(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        Os.write_synced(path, bytes)
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        if self.rename {
            return Err(std::io::Error::other("the file is in use by DCS"));
        }
        Os.rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> std::io::Result<()> {
        if self.remove {
            return Err(std::io::Error::other("busy"));
        }
        Os.remove_file(path)
    }
}

fn campaign(id: u64) -> pb::Campaign {
    pb::Campaign {
        id,
        name: format!("c{id}"),
        ..pb::Campaign::default()
    }
}

fn zip_of(m: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (n, d) in m {
        w.start_file(n.as_str(), o).expect("start");
        w.write_all(d).expect("write");
    }
    w.finish().expect("finish").into_inner()
}

/// The Caucasus fixture with its `mission` text changed by `f`.
fn with_mission(f: impl Fn(String) -> String) -> Vec<u8> {
    let mut m = shell::members(TEMPLATE).expect("members");
    for (n, d) in &mut m {
        if n == "mission" {
            *d = f(String::from_utf8(d.clone()).expect("text")).into_bytes();
        }
    }
    zip_of(&m)
}

/// A file that places a group named as the platform names one.
fn places_a_platform_name() -> Vec<u8> {
    with_mission(|t| {
        t.replacen(
            "[\"country\"] = {},",
            "[\"country\"] = { [1] = { [\"id\"] = 2, [\"name\"] = \"USA\", [\"vehicle\"] = { [\"group\"] = { [1] = { [\"name\"] = \"np!jqW1A\" } } } } },",
            1,
        )
    })
}

fn miz(dir: &crate::real::Missions) -> std::path::PathBuf {
    dir.dir.clone().expect("dir")
}

#[test]
fn a_play_copy_goes_to_the_copy_the_record_does_not_name() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let mut g = hub.lock();
    add_file_campaign(&mut g, &cfg, campaign(1), "Caucasus".into()).expect("add");
    let write = |g: &Inner| {
        let built = g
            .build_play_copy(1, &g.next_of(1))
            .expect("build")
            .expect("a build");
        g.write_play_copy(1, &built).expect("write").owed
    };
    let dcs = |c| format!("Z:\\m\\.nanoprobe\\{}\\Caucasus.miz", char::from(c));
    // No record: copy a. A record for a: copy b, then a again.
    assert_eq!(write(&g).path, dcs(b'a'));
    g.hold_copy(1, b'a');
    assert_eq!(write(&g).path, dcs(b'b'));
    g.hold_copy(1, b'b');
    let o = write(&g);
    assert_eq!((o.path.as_str(), o.copy), (dcs(b'a').as_str(), b'a'));
    // Both copies are on disk with the build's bytes, nothing else is written
    // in the copy folders, and the operator's file is untouched.
    for c in ["a", "b"] {
        let p = miz(&missions)
            .join(".nanoprobe")
            .join(c)
            .join("Caucasus.miz");
        assert!(shell::check(&std::fs::read(p).expect("copy"), "Caucasus").is_ok());
    }
    assert_eq!(
        std::fs::read(miz(&missions).join("Caucasus.miz")).expect("file"),
        TEMPLATE
    );
    let names = |dir: std::path::PathBuf| {
        let mut n: Vec<_> = std::fs::read_dir(dir)
            .expect("folder")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        n.sort();
        n
    };
    assert_eq!(names(miz(&missions).join(".nanoprobe/a")), ["Caucasus.miz"]);
    assert_eq!(names(miz(&missions).join(".nanoprobe/b")), ["Caucasus.miz"]);
    assert_eq!(names(miz(&missions).join(".nanoprobe")), ["a", "b"]);
}

#[test]
fn a_write_both_renames_of_which_are_refused_waits_and_lands_at_a_retry() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let path = miz(&missions)
        .join(".nanoprobe")
        .join("a")
        .join("Caucasus.miz");
    {
        let mut g = hub.lock();
        g.copy_fs = Box::new(Refuse {
            rename: true,
            remove: false,
        });
        add_file_campaign(&mut g, &cfg, campaign(1), "Caucasus".into()).expect("add");
        // The activation refuses nothing: it owes the load and keeps the
        // build in memory.
        g.activate(&cfg, 1).expect("activate");
        let o = owed(&g).expect("owed");
        assert!(
            o.cmd.is_none() && o.path.ends_with("a\\Caucasus.miz"),
            "{o:?}"
        );
        assert!(g.copy_held().expect("held").contains("in use by DCS"));
        assert!(!path.exists());
        let st = g.campaign_mission().expect("status");
        assert!(st.copy_error.contains("in use by DCS"), "{st:?}");
        for reason in [MissionReason::CopyHeld, MissionReason::LoadOwed] {
            assert!(st.reasons.contains(&(reason as i32)), "{reason:?}: {st:?}");
        }
    }
    // Nothing is sent while the copy waits, however long the steps run.
    steps(&hub, 200);
    assert!(mission_loads(&mut hub.lock()).is_empty());
    {
        // A retry that is refused again keeps the wait and the load owed.
        let mut g = hub.lock();
        g.copy_wait.as_mut().expect("wait").tried = Instant::now() - Duration::from_secs(5);
    }
    steps(&hub, 5);
    {
        let g = hub.lock();
        assert!(g.copy_held().is_some(), "refused again");
        assert!(
            g.copy_wait.as_ref().expect("wait").tried.elapsed() < Duration::from_secs(2),
            "tried again"
        );
    }
    // The next retry lands: the wait clears and the load goes out.
    {
        let mut g = hub.lock();
        g.copy_fs = Box::new(Os);
        g.copy_wait.as_mut().expect("wait").tried = Instant::now() - Duration::from_secs(5);
    }
    steps(&hub, 300);
    let mut g = hub.lock();
    assert!(g.copy_held().is_none());
    assert!(path.exists(), "the copy landed");
    let st = g.campaign_mission().expect("status");
    assert!(
        !st.reasons.contains(&(MissionReason::CopyHeld as i32)),
        "{st:?}"
    );
    assert_eq!(
        mission_loads(&mut g),
        ["Z:\\m\\.nanoprobe\\a\\Caucasus.miz"]
    );
}

#[test]
fn a_wait_ends_with_its_owed_load() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let mut g = hub.lock();
    g.copy_fs = Box::new(Refuse {
        rename: true,
        remove: false,
    });
    add_file_campaign(&mut g, &cfg, campaign(1), "Caucasus".into()).expect("add");
    g.activate(&cfg, 1).expect("activate");
    assert!(g.copy_held().is_some());
    g.suspend(&cfg, 1, None);
    assert!(g.copy_held().is_none(), "the suspend clears the owed load");
}

#[test]
fn the_other_copy_takes_a_write_when_one_rename_is_refused() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let mut g = hub.lock();
    add_file_campaign(&mut g, &cfg, campaign(1), "Caucasus".into()).expect("add");
    g.hold_copy(1, b'a');
    // Only the copy `b` is open to a write; `a` is the held one and is
    // refused too: both refused is `copy_held`.
    g.copy_fs = Box::new(Refuse {
        rename: true,
        remove: false,
    });
    let built = g.build_play_copy(1, &g.next_of(1)).expect("b").expect("b");
    let w = g.write_play_copy(1, &built).expect("write");
    assert!(w.wait.is_some());
    assert!(w.owed.path.ends_with("b\\Caucasus.miz"), "{}", w.owed.path);
}

#[test]
fn a_delete_removes_the_copies_unless_another_campaign_names_the_file() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let dir = miz(&missions);
    let copies = |dir: &Path| {
        ["a", "b"]
            .iter()
            .map(|c| dir.join(".nanoprobe").join(c).join("Caucasus.miz").exists())
            .collect::<Vec<_>>()
    };
    let mut g = hub.lock();
    add_file_campaign(&mut g, &cfg, campaign(1), "Caucasus".into()).expect("add");
    add_file_campaign(&mut g, &cfg, campaign(2), "Caucasus".into()).expect("add");
    copy::save(&Os, &dir, "Caucasus.miz", None, b"one").expect("a");
    copy::save(&Os, &dir, "Caucasus.miz", Some(b'a'), b"two").expect("b");
    assert_eq!(copies(&dir), [true, true]);
    // Campaign 1 still names the file: campaign 2's delete removes nothing.
    g.delete_campaign(&cfg, 2, "c2").expect("delete");
    assert_eq!(copies(&dir), [true, true]);
    // Campaign 1 alone: the copy the record names stays, the other goes.
    g.hold_copy(1, b'b');
    g.delete_campaign(&cfg, 1, "c1").expect("delete");
    assert_eq!(copies(&dir), [false, true]);
    // The operator's file is never removed.
    assert!(dir.join("Caucasus.miz").exists());
}

#[test]
fn a_removal_that_fails_is_left_and_a_finished_campaign_does_not_hold_the_file() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let dir = miz(&missions);
    let mut g = hub.lock();
    add_file_campaign(&mut g, &cfg, campaign(1), "Caucasus".into()).expect("add");
    add_file_campaign(&mut g, &cfg, campaign(2), "Caucasus".into()).expect("add");
    copy::save(&Os, &dir, "Caucasus.miz", None, b"one").expect("a");
    // Campaign 1 is finished: campaign 2's delete may remove the copies, and
    // the file system refuses: they stay, and the delete still succeeds.
    g.campaigns.get_mut(&1).expect("slot").meta.state = pb::CampaignState::Finished as i32;
    g.copy_fs = Box::new(Refuse {
        rename: false,
        remove: true,
    });
    g.delete_campaign(&cfg, 2, "c2").expect("delete");
    assert!(dir.join(".nanoprobe/a/Caucasus.miz").exists());
    g.copy_fs = Box::new(Os);
    g.remove_play_copies(1, "Caucasus.miz");
    assert!(!dir.join(".nanoprobe/a/Caucasus.miz").exists());
}

#[test]
fn a_build_uses_the_last_good_copy_when_the_operator_s_file_fails_a_check() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let mut g = hub.lock();
    add_file_campaign(&mut g, &cfg, campaign(1), "Caucasus".into()).expect("add");
    let file = miz(&missions).join("Caucasus.miz");
    for (bytes, check) in [
        (b"not a zip".to_vec(), "does not parse"),
        (places_a_platform_name(), "places the platform name"),
        (vec![0u8; 17 * 1024 * 1024], "at most"),
    ] {
        std::fs::write(&file, bytes).expect("file");
        let b = g
            .build_play_copy(1, &g.next_of(1))
            .expect("the last good copy builds")
            .expect("a build");
        assert!(b.accepted.is_none());
        assert!(
            b.rejected.as_deref().expect("rejected").contains(check),
            "{check}: {:?}",
            b.rejected
        );
        assert!(shell::check(&b.bytes, "Caucasus").is_ok());
    }
    // A file that cannot be read at all.
    std::fs::remove_file(&file).expect("remove");
    let b = g
        .build_play_copy(1, &g.next_of(1))
        .expect("build")
        .expect("a build");
    assert!(b.rejected.is_some() && b.accepted.is_none());
    // A file that passes becomes the copy to keep, and a different theater
    // does not pass.
    std::fs::write(&file, TEMPLATE).expect("file");
    let b = g
        .build_play_copy(1, &g.next_of(1))
        .expect("build")
        .expect("a build");
    assert!(b.rejected.is_none());
    assert_eq!(b.accepted.expect("accepted").body, TEMPLATE);
    let mut other = shell::members(TEMPLATE).expect("members");
    for (n, d) in &mut other {
        if n == "theatre" {
            *d = b"Syria".to_vec();
        }
    }
    std::fs::write(&file, zip_of(&other)).expect("file");
    let b = g
        .build_play_copy(1, &g.next_of(1))
        .expect("build")
        .expect("a build");
    assert!(b.rejected.expect("rejected").contains("theater"));
}

#[test]
fn only_a_load_replaces_the_last_good_copy() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let mut g = hub.lock();
    add_file_campaign(&mut g, &cfg, campaign(1), "Caucasus".into()).expect("add");
    let edited = shell::write(
        TEMPLATE,
        &Runtime {
            start: Some(Start {
                year: 2030,
                month: 2,
                day: 3,
                seconds: 4000,
            }),
            ..Runtime::default()
        },
    )
    .expect("edited");
    std::fs::write(miz(&missions).join("Caucasus.miz"), &edited).expect("file");
    // UpdateMission checks against the edited file and keeps the old copy.
    let next = crate::next::Next {
        forced: [("labels".to_owned(), Lv::Number(1.0))].into(),
        ..crate::next::Next::default()
    };
    g.set_next(1, &next).expect("update");
    assert_eq!(g.last_good_of(1).expect("copy").body, TEMPLATE);
    // An activation is a load: it keeps the file as it was read, and the API
    // shows it.
    g.activate(&cfg, 1).expect("activate");
    let kept = g.last_good_of(1).expect("copy");
    assert_eq!(kept.body, edited);
    let shown = g.campaigns[&1].meta.last_good.clone().expect("shown");
    assert_eq!(shown.sha256, kept.sha256.to_vec());
    assert_eq!(shown.size, edited.len() as u64);
    // The build wrote the forced option and the clock reached into the copy
    // and the record.
    let written = std::fs::read(miz(&missions).join(".nanoprobe/a/Caucasus.miz")).expect("copy");
    let m = shell::members(&written).expect("members");
    let text = String::from_utf8(
        m.iter()
            .find(|(n, _)| n == "mission")
            .expect("mission")
            .1
            .clone(),
    )
    .expect("text");
    assert!(text.contains("[\"labels\"] = 1,"), "{text}");
    assert_eq!(
        g.clock_ms(1),
        g.campaigns[&1].meta.clock.as_ref().map(ms_of)
    );
}

#[test]
fn update_mission_refuses_what_the_source_cannot_take() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let mut g = hub.lock();
    add_file_campaign(&mut g, &cfg, campaign(1), "Caucasus".into()).expect("add");
    // A country the file's lists do not hold.
    let e = g
        .set_next(
            1,
            &crate::next::Next {
                coalitions: vec![(9999, crate::next::Side::Red)],
                ..crate::next::Next::default()
            },
        )
        .expect_err("not a country");
    assert_eq!(e.code(), Code::InvalidArgument);
    assert!(e.message().contains("not a DCS country"), "{}", e.message());
    // A country the lists hold is taken.
    g.set_next(
        1,
        &crate::next::Next {
            coalitions: vec![(80, crate::next::Side::Red)],
            ..crate::next::Next::default()
        },
    )
    .expect("a country");
    // An airport the file does not hold, and a briefing image nothing holds.
    let e = g
        .set_next(
            1,
            &crate::next::Next {
                dynamic: vec![shell::DynamicSpawn {
                    airbase: 98_765,
                    enabled: true,
                    hot_start: false,
                }],
                ..crate::next::Next::default()
            },
        )
        .expect_err("airport");
    assert!(e.message().contains("airport 98765"), "{}", e.message());
    let mut images = <shell::content::Images>::default();
    images[0] = Some(vec!["missing.png".to_owned()]);
    let e = g
        .set_next(
            1,
            &crate::next::Next {
                images,
                ..crate::next::Next::default()
            },
        )
        .expect_err("image");
    assert!(e.message().contains("briefing image"), "{}", e.message());
    // Nothing was stored by the refusals: the last call that passed stands.
    assert_eq!(g.next_of(1).coalitions, vec![(80, crate::next::Side::Red)]);
    assert_eq!(g.last_good_of(1).expect("copy").body, TEMPLATE);
}

#[test]
fn a_play_copy_with_no_folder_key_names_the_key() {
    let (_dir, mut missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    add_file_campaign(&mut hub.lock(), &cfg, campaign(1), "Caucasus".into()).expect("add");
    drop(hub);
    missions.dcs_dir = String::new();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let mut g = hub.lock();
    add_file_campaign(&mut g, &cfg, campaign(2), "Caucasus".into()).expect("add");
    let e = g.activate(&cfg, 2).expect_err("no dcs_dir");
    assert!(e.message().starts_with("the play copy"), "{}", e.message());
    assert!(
        e.message().contains("[missions] dcs_dir"),
        "{}",
        e.message()
    );
    assert!(g.active.is_none(), "nothing was opened");
}

#[test]
fn an_activation_of_a_campaign_that_names_no_file_is_refused() {
    let (_dir, missions, cfg) = owed_setup();
    let hub = folder_hub(&cfg, &missions, 0x1000);
    hub.start();
    let mut g = hub.lock();
    g.add_campaign(&cfg, campaign(1), "Caucasus".into())
        .expect("add");
    let e = g.activate(&cfg, 1).expect_err("no file");
    assert_eq!(e.code(), Code::FailedPrecondition);
    assert_eq!(
        errors::reason(&e),
        pb::ErrorReason::MissionFileRejected,
        "{e}"
    );
    assert!(
        e.message().contains("names no mission file"),
        "{}",
        e.message()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_campaign_checks_the_file_and_keeps_it() {
    let s = served_folder().await;
    let missions = s._dirs.path().join("missions");
    std::fs::write(missions.join("Junk.miz"), b"x").expect("junk");
    std::fs::write(missions.join("Platform.miz"), places_a_platform_name()).expect("platform");
    std::fs::write(missions.join("Big.miz"), vec![0u8; 17 * 1024 * 1024]).expect("big");
    let mut no_theatre = shell::members(TEMPLATE).expect("members");
    no_theatre.retain(|(n, _)| n != "theatre");
    std::fs::write(missions.join("NoTheatre.miz"), zip_of(&no_theatre)).expect("theatre");
    std::fs::create_dir(missions.join("Folder.miz")).expect("dir");
    let lease = lease_of(&s.channel).await;
    let mut campaigns = CampaignServiceClient::new(s.channel.clone());
    let make = |name: &str, file: &str| {
        let mut r = create(&lease, name, "Caucasus", false);
        r.mission_file = file.into();
        r
    };
    let before = entries(&s.store);
    // Each refusal names its reason and creates nothing.
    for (file, code, reason, text) in [
        (
            "../x.miz",
            Code::InvalidArgument,
            pb::ErrorReason::InvalidField,
            "",
        ),
        (
            "x.txt",
            Code::InvalidArgument,
            pb::ErrorReason::InvalidField,
            "",
        ),
        (
            "sub/x.miz",
            Code::InvalidArgument,
            pb::ErrorReason::InvalidField,
            "",
        ),
        (
            "Nope.miz",
            Code::NotFound,
            pb::ErrorReason::MissionFileNotFound,
            "",
        ),
        (
            "Folder.miz",
            Code::NotFound,
            pb::ErrorReason::MissionFileNotFound,
            "",
        ),
        (
            "Junk.miz",
            Code::FailedPrecondition,
            pb::ErrorReason::MissionFileRejected,
            "does not parse",
        ),
        (
            "Big.miz",
            Code::FailedPrecondition,
            pb::ErrorReason::MissionFileRejected,
            "at most",
        ),
        (
            "NoTheatre.miz",
            Code::FailedPrecondition,
            pb::ErrorReason::MissionFileRejected,
            "has no theatre",
        ),
        (
            "Platform.miz",
            Code::FailedPrecondition,
            pb::ErrorReason::MissionFileRejected,
            "places the platform name",
        ),
    ] {
        let e = campaigns
            .create_campaign(make("x", file))
            .await
            .expect_err(file);
        assert_eq!(e.code(), code, "{file}: {e}");
        assert_eq!(errors::reason(&e), reason, "{file}: {e}");
        assert_eq!(
            errors::detail(&e).expect("detail").field,
            "mission_file",
            "{file}"
        );
        assert!(e.message().contains(text), "{file}: {}", e.message());
    }
    assert_eq!(entries(&s.store), before, "nothing was created");
    // A file that passes: the clock is the file's date and start time, and the
    // file's bytes are the last good copy.
    let a = campaigns
        .create_campaign(make("a", "Caucasus.miz"))
        .await
        .expect("create")
        .into_inner()
        .campaign
        .expect("campaign");
    let want = shell::start_of(TEMPLATE).expect("start").unix_ms();
    assert_eq!(a.clock.as_ref().map(ms_of), Some(want));
    assert_eq!(a.theater, "Caucasus");
    assert_eq!(a.mission_file, "Caucasus.miz");
    let shown = a.last_good.expect("last good");
    assert_eq!(shown.size, TEMPLATE.len() as u64);
    assert_eq!(
        shown.sha256,
        LastGood::new(TEMPLATE.to_vec(), 0).sha256.to_vec()
    );
    assert_eq!(
        s.hub.lock().last_good_of(a.id).expect("kept").body,
        TEMPLATE
    );
    // A clock the call gives is kept.
    let mut r = make("b", "Caucasus.b.miz");
    r.clock = Some(prost_types::Timestamp {
        seconds: 1_500_000_000,
        nanos: 0,
    });
    let b = campaigns
        .create_campaign(r)
        .await
        .expect("create b")
        .into_inner()
        .campaign
        .expect("campaign");
    assert_eq!(b.clock.map(|c| c.seconds), Some(1_500_000_000));
    // The file name is named by campaign `a` until it is finished.
    let e = campaigns
        .create_campaign(make("again", "Caucasus.miz"))
        .await
        .expect_err("in use");
    assert_eq!(e.code(), Code::AlreadyExists, "{e}");
    assert_eq!(errors::reason(&e), pb::ErrorReason::MissionFileInUse);
    assert!(e.message().contains(&a.id.to_string()), "{}", e.message());
    // A name that differs only in case is the same file on Windows.
    let e = campaigns
        .create_campaign(make("again", "CAUCASUS.miz"))
        .await
        .expect_err("in use, in another case");
    assert_eq!(errors::reason(&e), pb::ErrorReason::MissionFileInUse);
    let finish = pb::FinishCampaignRequest {
        lease: Some(lease.clone()),
        campaign_id: a.id,
        idempotency: Some(pb::Idempotency {
            key: "finish-a".into(),
        }),
        ..pb::FinishCampaignRequest::default()
    };
    campaigns.finish_campaign(finish).await.expect("finish");
    campaigns
        .create_campaign(make("again", "Caucasus.miz"))
        .await
        .expect("the name is free again");
    let _ = s.stop.send(());
    s.task.await.expect("join").expect("serve");
}
