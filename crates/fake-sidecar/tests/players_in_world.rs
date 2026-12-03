//! Player aircraft in the World service, through the API on the fake sim:
//! the adopted group in ListWorld, QueryArea and WatchWorld, `managed_only`,
//! the flight state, the end of the adoption, and the last known state on
//! world events (spec/world.md, "Adopted entities", "Flight state", "Events
//! and the store").

use std::time::Duration;

use nanoprobe_api::config::Config;
use nanoprobe_api::hub::Hub;
use nanoprobe_fake_sidecar::{fake_config, in_process};
use nanoprobe_proto::v1alpha1::campaign_service_client::CampaignServiceClient;
use nanoprobe_proto::v1alpha1::events_service_client::EventsServiceClient;
use nanoprobe_proto::v1alpha1::players_service_client::PlayersServiceClient;
use nanoprobe_proto::v1alpha1::session_service_client::SessionServiceClient;
use nanoprobe_proto::v1alpha1::world_service_client::WorldServiceClient;
use nanoprobe_proto::v1alpha1::{
    self as pb, AcquireLeaseRequest, CreateCampaignRequest, Idempotency, Lease,
};
use nanoprobe_sim_fake::FakeSim;
use tonic::transport::Channel;

const UCID: &str = "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";

fn cfg() -> Config {
    Config {
        listen: "127.0.0.1:0".parse().expect("addr"),
        step: Duration::from_millis(2),
        ..Config::default()
    }
}

async fn lease(ch: &Channel) -> Lease {
    SessionServiceClient::new(ch.clone())
        .acquire_lease(AcquireLeaseRequest::default())
        .await
        .expect("lease")
        .into_inner()
        .lease
        .expect("lease")
}

async fn campaign(ch: &Channel, l: &Lease) -> u64 {
    CampaignServiceClient::new(ch.clone())
        .create_campaign(CreateCampaignRequest {
            lease: Some(l.clone()),
            name: "players".into(),
            mission_file: "Caucasus.miz".into(),
            activate: true,
            idempotency: Some(Idempotency {
                key: "create".into(),
            }),
            ..CreateCampaignRequest::default()
        })
        .await
        .expect("create")
        .into_inner()
        .campaign
        .expect("campaign")
        .id
}

fn fake<T>(hub: &Hub, f: impl FnOnce(&mut FakeSim) -> T) -> T {
    let mut g = hub.lock();
    let sim = g
        .backend
        .as_any()
        .and_then(|a| a.downcast_mut::<FakeSim>())
        .expect("the fake sim");
    f(sim)
}

async fn until<F, Fut>(mut ok: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if ok().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the state is reached");
}

/// The groups ListWorld gives with `filter`.
async fn groups(ch: &Channel, filter: pb::WorldFilter) -> (u64, Vec<pb::Group>) {
    let mut s = WorldServiceClient::new(ch.clone())
        .list_world(pb::ListWorldRequest {
            filter: Some(filter),
        })
        .await
        .expect("list")
        .into_inner();
    let mut out = Vec::new();
    let mut revision = 0;
    while let Some(page) = s.message().await.expect("page") {
        revision = page.revision;
        out.extend(page.entities.into_iter().filter_map(|e| match e.kind {
            Some(pb::entity::Kind::Group(g)) => Some(g),
            _ => None,
        }));
    }
    (revision, out)
}

async fn world_events(ch: &Channel, c: u64, dcs_id: u32) -> Vec<pb::WorldEvent> {
    EventsServiceClient::new(ch.clone())
        .read_events(pb::ReadEventsRequest {
            filter: Some(pb::EventFilter {
                campaign_id: c,
                ..pb::EventFilter::default()
            }),
            after_sequence: 0,
            limit: 10_000,
        })
        .await
        .expect("events")
        .into_inner()
        .events
        .into_iter()
        .filter_map(|e| match e.body {
            Some(pb::event::Body::World(w)) if w.dcs_id == dcs_id => Some(w),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_player_aircraft_is_in_the_world_with_its_flight_state_until_the_leave() {
    let (hub, ch) = in_process(cfg(), fake_config()).await.expect("server");
    let l = lease(&ch).await;
    let c = campaign(&ch, &l).await;
    until(|| async { fake(&hub, |s| s.attached()) }).await;
    fake(&hub, |s| {
        s.connect_client(2, UCID, "Ann", 2);
        s.client_slot(2, 2, "m1");
    });
    let players = PlayersServiceClient::new(ch.clone());
    until(|| {
        let mut p = players.clone();
        async move {
            p.list_players(pb::ListPlayersRequest::default())
                .await
                .is_ok_and(|r| r.into_inner().players.len() == 1)
        }
    })
    .await;
    let object = fake(&hub, |s| s.birth_client_unit_in("m1", 77, "F-16C_50"));
    let all = || pb::WorldFilter {
        campaign_id: c,
        ..pb::WorldFilter::default()
    };
    until(|| async { groups(&ch, all()).await.1.iter().any(|g| !g.managed) }).await;
    let (_, gs) = groups(&ch, all()).await;
    let g = gs.iter().find(|g| !g.managed).expect("the adopted group");
    assert_eq!(g.state, pb::EntityState::Live as i32);
    assert_eq!(g.spec_revision, 0);
    assert_eq!(g.units.len(), 1);
    let u = &g.units[0];
    let (unit, group) = (u.id, g.id);
    assert_eq!(u.group_id, group);
    assert_eq!(u.label, "client-m1");
    assert_eq!(u.r#type, "F-16C_50");
    // The first read says it is on the ground.
    until(|| async {
        groups(&ch, all()).await.1.iter().any(|g| {
            g.id == group
                && g.units[0].flight_state == pb::FlightState::Ground as i32
                && g.units[0].flight_state_at.is_some()
                && g.units[0].sampled.is_some()
        })
    })
    .await;

    // managed_only leaves it out; QueryArea finds it where it is.
    let (_, managed) = groups(
        &ch,
        pb::WorldFilter {
            managed_only: true,
            ..all()
        },
    )
    .await;
    assert!(managed.iter().all(|g| g.id != group));
    let area = WorldServiceClient::new(ch.clone())
        .query_area(pb::QueryAreaRequest {
            filter: Some(pb::WorldFilter {
                center: Some(pb::Position {
                    theater: "Caucasus".into(),
                    north: 0.0,
                    east: 0.0,
                    alt: 0.0,
                }),
                radius: 1_000.0,
                ..all()
            }),
        })
        .await
        .expect("area")
        .into_inner();
    assert!(area.entities.iter().any(|e| matches!(
        &e.kind,
        Some(pb::entity::Kind::Group(g)) if g.id == group
    )));

    // A watch sees the takeoff, then the leave: the last state, then the
    // removal with its cause.
    let (revision, _) = groups(&ch, all()).await;
    let mut watch = WorldServiceClient::new(ch.clone())
        .watch_world(pb::WatchWorldRequest {
            filter: Some(all()),
            since_revision: revision,
            ..pb::WatchWorldRequest::default()
        })
        .await
        .expect("watch")
        .into_inner();
    fake(&hub, |s| s.takeoff(object));
    let mut air = false;
    let mut last_upsert = None;
    let mut removal = None;
    tokio::time::timeout(Duration::from_secs(20), async {
        while removal.is_none() {
            let m = watch.message().await.expect("watch").expect("a message");
            for ch in m.changes {
                match ch.change {
                    Some(pb::world_change::Change::Upsert(pb::Entity {
                        kind: Some(pb::entity::Kind::Group(g)),
                    })) if g.id == group => {
                        if !air && g.units[0].flight_state == pb::FlightState::Air as i32 {
                            air = true;
                            fake(&hub, |s| s.leave_client_unit(object));
                        }
                        last_upsert = Some(g);
                    }
                    Some(pb::world_change::Change::Removal(r)) if r.id == group => {
                        removal = Some(r);
                    }
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("the removal arrives");
    let r = removal.expect("removal");
    assert_eq!(r.cause, pb::RemovalCause::AdoptionEnded as i32);
    let last = last_upsert.expect("the last state");
    assert_eq!(last.units[0].id, unit);
    assert_eq!(last.units[0].left, pb::UnitLeft::Missing as i32);
    assert!(groups(&ch, all()).await.1.iter().all(|g| g.id != group));

    // The takeoff and the leave carry the unit's last known state.
    until(|| async { !world_events(&ch, c, 21).await.is_empty() }).await;
    let takeoff = world_events(&ch, c, 3).await.remove(0);
    assert_eq!(takeoff.initiator_id, Some(unit));
    let s = takeoff.initiator_state.expect("a state");
    assert_eq!(s.flight_state, pb::FlightState::Air as i32);
    let leave = world_events(&ch, c, 21).await.remove(0);
    // The event comes before the unit's OBJECT_GONE (MISSING) in the stream,
    // so the unit is still known and its state is attached (LIVE, results
    // 2026-12-01, "Player aircraft").
    assert_eq!(leave.initiator_id, Some(unit));
    let s = leave.initiator_state.expect("a state");
    assert_eq!(s.flight_state, pb::FlightState::Air as i32);
    assert!(s.position.is_some() && s.sampled.is_some());
    assert!(leave.target_state.is_none());
}
