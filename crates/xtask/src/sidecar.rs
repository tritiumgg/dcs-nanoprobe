//! `sidecar <name> [--part all|conformance|hello|template|static-template|static-replace|drawing-layers|typed-shapes|mission-content|template-heliport --file FILE|payload-preset|shell [--template FILE]]`:
//! the S17 live test, with `--part shell` the S19 one (`shell_live.rs`),
//! with `--part template` a group made from a group template file
//! (`shell_live/template.rs`), with `--part static-template` the groups
//! and statics of a static template file (`shell_live/static_template.rs`),
//! with `--part drawing-layers` markup groups of drawings (`shell_live/drawing_layers.rs`), with `--part typed-shapes` typed drawing shapes (`shell_live/typed_shapes.rs`), with `--part mission-content` weather, briefing, mission files and effects (`shell_live/mission_content.rs`), with `--part static-replace` the revision of statics in place
//! (`shell_live/static_replace.rs`), with `--part template-heliport` a given static template that holds a
//! heliport, its airbase and warehouse (`shell_live/template_heliport.rs`),
//! and with `--part payload-preset` an aircraft given a payload preset
//! (`shell_live/payload_preset.rs`), on a docker-wine target, and
//! static-template and payload-preset also on a windows-ssh target
//! (`sidecar_windows.rs`); template-heliport, static-replace and drawing-layers run on docker-wine only. On docker-wine the product's sidecar runs in a container of its own
//! that shares the game container's network namespace, as the example
//! compose overlay in `deploy/` sets it up, but started by hand and removed
//! at the end: the target's compose file is not touched.
//!
//! The game container's `/dev/shm` is its own, so the run moves the mapped
//! file to `nanoprobe/dev/sidecar/` in the profile, a folder on a volume the
//! host can bind into the sidecar's container. In order:
//!
//! 1. builds the agent with the eval channel, `conformance-probe` and
//!    `nanoprobe-sidecar` as static Linux programs (the sidecar needs zig as
//!    its C compiler: `mise install`), and deploys the agent;
//! 2. points `agent.toml`'s `map_path` at the folder, restarts DCS, and loads
//!    a fresh shell mission from `tests/fixtures/templates/caucasus.miz`;
//! 3. checks with `land.getSurfaceType` that the hello's route and the
//!    suite's spawn point are on land;
//! 4. builds the image from `deploy/Dockerfile` in a temporary folder on the
//!    host;
//! 5. `conformance`: runs `conformance-probe` in that image, in the shared
//!    namespace, with the suite's mission load a `MISSION_LOAD` of the shell;
//! 6. `hello`: runs the image's own command (`nanoprobe-sidecar run`) with a
//!    listener on the game container's address and a tokens file holding the
//!    hash of a token made for the run, forwards a loopback port here to it
//!    over SSH, and runs the Rust and the Python hello campaigns against it,
//!    unchanged;
//! 7. removes the containers, the image, the build cache (when it was empty
//!    before), the host folder and the map folder, and puts `agent.toml`
//!    back. The target keeps the deployed build; the caller restores it.
//!
//! The simulation is held running while a probe or a hello runs. Everything
//! goes under `bundles/sidecar-<name>-<time>/`, with `sidecar.json`, the
//! run's verdict.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::install::{AGENT_TOML, Profile as _, TOKEN};
use crate::profile::Target;
use crate::sampling::live::{self, Run};
use crate::ssh::{self, quote};
use crate::{bundle, link};

/// The map folder, under the profile.
pub(crate) const MAP_DIR: &str = "nanoprobe/dev/sidecar";
/// The mission folder of `[missions]`, under the profile: the run makes it
/// and removes it.
pub(crate) const MISSIONS_DIR: &str = "nanoprobe/missions";
/// The shell part's campaign store, under the profile: the run makes it and
/// removes it.
const STORE_DIR: &str = "nanoprobe/dev/sidecar-store";
/// The image's tag.
pub(crate) const IMAGE: &str = "nanoprobe-sidecar:xtask";
/// The containers' names.
const PROBE_C: &str = "nanoprobe-xtask-conformance";
const SIDECAR_C: &str = "nanoprobe-xtask-sidecar";
/// The API port inside the shared namespace.
pub(crate) const API_PORT: u16 = 47311;
/// The run's lease lifetime. The drivers renew between calls, but one eval
/// over SSH or a hold during a map load can take longer than the default
/// 30 s, and a lost lease ends the run on a refusal no test meant.
pub(crate) const LEASE_TTL_S: u64 = 300;
/// Model seconds each hold runs.
const HOLD_S: f64 = 15.0;
/// How long a probe or a hello may take, seconds.
const LIMIT_S: u64 = 900;
/// The hello's route, from examples/hello-rust (start, end); the suite
/// spawns at the start.
pub(crate) const HELLO_POINTS: [(f64, f64); 2] = [(-290_000.0, 680_000.0), (-289_000.0, 680_000.0)];

const USAGE: &str = "usage: cargo xtask sidecar <name> [--part all|conformance|hello|template|static-template|static-replace|drawing-layers|typed-shapes|mission-content|template-heliport --file FILE|payload-preset|players-in-world|shell [--template FILE]]
       cargo xtask sidecar <windows-ssh name> --part saved-files --stm PATH --preset PATH --preset-name NAME";

/// The parts that drive one API test against the sidecar and stop it.
const ONE_API_PART: [&str; 9] = [
    "template",
    "static-template",
    "static-replace",
    "drawing-layers",
    "typed-shapes",
    "mission-content",
    "template-heliport",
    "payload-preset",
    "players-in-world",
];

pub fn command(repository: &Path, args: &[&str]) -> Result<ExitCode, String> {
    if let [
        name,
        "--part",
        "saved-files",
        "--stm",
        stm,
        "--preset",
        preset,
        "--preset-name",
        preset_name,
    ] = args
    {
        if !matches!(crate::target(name)?, Target::WindowsSsh { .. }) {
            return Err("--part saved-files runs on a windows-ssh target".into());
        }
        let saved = crate::shell_live::saved_files::Saved {
            stm: (*stm).to_owned(),
            preset: (*preset).to_owned(),
            preset_name: (*preset_name).to_owned(),
        };
        // Refused before anything touches the target.
        saved.folders()?;
        return crate::sidecar_windows::run(repository, name, "saved-files", Some(&saved));
    }
    let (name, part, template) = match args {
        [name] => (*name, "all", None),
        [name, "--part", p]
            if [
                "all",
                "conformance",
                "hello",
                "template",
                "static-template",
                "static-replace",
                "drawing-layers",
                "typed-shapes",
                "mission-content",
                "payload-preset",
                "players-in-world",
                "campaign-mission",
                "shell",
            ]
            .contains(p) =>
        {
            (*name, *p, None)
        }
        [name, "--part", "shell", "--template", t] => (*name, "shell", Some(*t)),
        [name, "--part", "template-heliport", "--file", f] => {
            (*name, "template-heliport", Some(*f))
        }
        _ => return Err(USAGE.into()),
    };
    let template = template
        .map(|t| std::fs::read(t).map_err(|e| format!("{t}: {e}")))
        .transpose()?;
    if part == "template-heliport" {
        // FILE is checked before the target is touched.
        crate::shell_live::template_heliport::layout(template.as_deref().unwrap_or_default())?;
    }
    if matches!(crate::target(name)?, Target::WindowsSsh { .. }) {
        if part == "template-heliport"
            || part == "static-replace"
            || part == "drawing-layers"
            || part == "typed-shapes"
            || part == "mission-content"
        {
            return Err(format!("{part} runs on a docker-wine target"));
        }
        return crate::sidecar_windows::run(repository, name, part, None);
    }
    let Target::DockerWine { ssh, container, .. } = crate::target(name)? else {
        return Err("sidecar runs on a docker-wine target".into());
    };
    let live::Opened { run, shell, .. } = live::open(repository, name, "sidecar")?;
    let host = Host { ssh, container };
    let started = bundle::utc_now();
    let mut results = json!({});
    let result = attempt(
        repository,
        &run,
        &host,
        name,
        part,
        &shell,
        template.as_deref(),
        &mut results,
    );
    // A person hold (NP_SHELL_PERSON) runs only its own item; what the person
    // saw is recorded by hand.
    let keys: &[&str] = if part == "shell" && results.get("person").is_some() {
        &[]
    } else if part == "template" {
        &["template"]
    } else if part == "static-template" {
        &["static_template"]
    } else if part == "static-replace" {
        &["static_replace"]
    } else if part == "drawing-layers" {
        &["drawing_layers"]
    } else if part == "typed-shapes" {
        &["typed_shapes"]
    } else if part == "mission-content" {
        &["mission_content"]
    } else if part == "template-heliport" {
        &["template_heliport"]
    } else if part == "payload-preset" {
        &["payload_preset"]
    } else if part == "players-in-world" {
        &["players_in_world"]
    } else if part == "campaign-mission" {
        &["campaign_mission"]
    } else if part == "shell" {
        &[
            "reload",
            "theaters",
            "own_template",
            "finished",
            "hung",
            "killed",
        ]
    } else {
        &[
            "conformance",
            "hello_rust",
            "hello_python",
            "hello_play_copy_written",
        ]
    };
    let ok = result.is_ok()
        && keys
            .iter()
            .filter(|k| {
                part == "all"
                    || part == "shell"
                    || part == "static-template"
                    || part == "static-replace"
                    || part == "drawing-layers"
                    || part == "typed-shapes"
                    || part == "mission-content"
                    || part == "template-heliport"
                    || part == "payload-preset"
                    || part == "players-in-world"
                    || part == "campaign-mission"
                    || k.starts_with(part)
            })
            // A skipped item is reported, not failed.
            .all(|k| results[k]["pass"] == json!(true) || results[k]["skipped"].is_string())
        // A clean stop of the sidecar's container.
        && (part == "conformance" || results["sidecar"]["exit_code_after_stop"] == json!("0"));
    let out = json!({
        "target": name,
        "part": part,
        "started": started,
        "ended": bundle::utc_now(),
        "results": results,
        "error": result.as_ref().err(),
        "agent_build": crate::soak::agent_build(name),
        "provenance": crate::soak::platform_provenance(name),
        "ok": ok,
    });
    let path = run.folder.join("sidecar.json");
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("{}: {e}", path.display()))?;
    // A person hold has no verdict of its own: "HELD" says only that the
    // hold ran and ended cleanly.
    let held = results.get("person").is_some();
    println!(
        "== {}: {}",
        match (held, ok) {
            (true, true) => "HELD",
            (_, true) => "PASS",
            (_, false) => "FAIL",
        },
        path.display()
    );
    result?;
    Ok(if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// The SSH host and the game container on it.
pub(crate) struct Host {
    pub(crate) ssh: String,
    pub(crate) container: String,
}

impl Host {
    /// Run `script` with `sh` on the host, `args` as `$1`, `$2`, ...
    pub(crate) fn sh(&self, script: &str, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
        let mut remote = format!("sh -c {} sh", quote(script));
        for a in args {
            remote.push(' ');
            remote.push_str(&quote(a));
        }
        let o = ssh::run(&self.ssh, &remote, input)?;
        if o.code != Some(0) {
            return Err(format!(
                "on the host, `{script}` failed: {}",
                o.stderr.trim()
            ));
        }
        Ok(o.stdout)
    }

    pub(crate) fn text(&self, script: &str, args: &[&str]) -> Result<String, String> {
        Ok(String::from_utf8_lossy(&self.sh(script, args, b"")?)
            .trim()
            .to_owned())
    }

    /// The host path of `inside`, a path in the game container on a bind
    /// mount.
    pub(crate) fn host_path(&self, inside: &str) -> Result<String, String> {
        let mounts = self.text(
            "docker inspect -f '{{range .Mounts}}{{if eq .Type \"bind\"}}{{.Source}}|{{.Destination}}{{println}}{{end}}{{end}}' \"$1\"",
            &[&self.container],
        )?;
        mounts
            .lines()
            .filter_map(|l| l.split_once('|'))
            .filter(|(_, d)| {
                inside == *d || inside.starts_with(&format!("{}/", d.trim_end_matches('/')))
            })
            .max_by_key(|(_, d)| d.len())
            .map(|(s, d)| {
                format!(
                    "{}{}",
                    s.trim_end_matches('/'),
                    &inside[d.trim_end_matches('/').len()..]
                )
            })
            .ok_or_else(|| format!("{inside} is on no bind mount of the game container"))
    }
}

#[allow(clippy::too_many_arguments)]
fn attempt(
    repository: &Path,
    run: &Run,
    host: &Host,
    name: &str,
    part: &str,
    shell: &[u8],
    template: Option<&[u8]>,
    results: &mut Value,
) -> Result<(), String> {
    let probe = link::build_linux_bins(&[("nanoprobe-fake-agent", "conformance-probe")])?
        .pop()
        .ok_or("conformance-probe was not built")?;
    let sidecar = build_sidecar(repository)?;
    // Which code ran: the tree and the sidecar program's hash.
    results["tree"] = json!(tree(repository));
    results["sidecar_sha256"] = json!(hex(&Sha256::digest(
        std::fs::read(&sidecar).map_err(|e| format!("{}: {e}", sidecar.display()))?
    )));
    println!("== deploy --dev");
    crate::deploy(name, None, true, false)?;
    let old = run
        .remote
        .read(AGENT_TOML)?
        .ok_or("no agent.toml on the target")?;
    let profile = run.remote.full_path("");
    let profile = profile.trim_end_matches('/');
    let map_dir = format!("{profile}/{MAP_DIR}");
    let missions_dir = format!("{profile}/{MISSIONS_DIR}");
    if !run
        .sh("test -e \"$1\" && echo yes || true", &[&missions_dir])?
        .is_empty()
    {
        return Err(format!(
            "{MISSIONS_DIR} exists on the target; the run makes it and removes it, so it does not run"
        ));
    }
    run.sh("mkdir -p \"$1\"", &[&map_dir])?;
    let windows_map = format!(
        "Z:{}",
        format!("{map_dir}/nanoprobe.map").replace('/', "\\")
    );
    run.remote.write(
        AGENT_TOML,
        with_map_path(&String::from_utf8_lossy(&old), &windows_map)?.as_bytes(),
    )?;
    let dir = format!("/tmp/nanoprobe-sidecar-{}", bundle::stamp());
    let cache_was_empty = host
        .text("docker system df --format '{{.Type}}|{{.TotalCount}}'", &[])?
        .lines()
        .any(|l| l == "Build Cache|0");
    let result = with_map(
        repository, run, host, name, part, shell, template, &probe, &sidecar, profile, &map_dir,
        &dir, results,
    );
    // Put everything back, whatever the outcome; each step goes on after a
    // failed one.
    let mut cleanup = Vec::new();
    for c in [PROBE_C, SIDECAR_C] {
        if let Ok(logs) = host.sh("docker logs \"$1\" 2>&1 || true", &[c], b"") {
            let _ = std::fs::write(run.folder.join(format!("{c}.log")), logs);
        }
    }
    let steps: [(&str, String); 4] = [
        (
            "containers",
            format!("docker rm -f {PROBE_C} {SIDECAR_C} >/dev/null 2>&1 || true"),
        ),
        (
            "image",
            format!("docker rmi {IMAGE} >/dev/null 2>&1 || true"),
        ),
        (
            "build cache",
            if cache_was_empty {
                "docker builder prune -af >/dev/null".into()
            } else {
                "true".into()
            },
        ),
        ("host folder", "rm -rf \"$1\"".into()),
    ];
    for (what, script) in steps {
        if let Err(e) = host.sh(&script, &[&dir], b"") {
            cleanup.push(format!("{what}: {e}"));
        }
    }
    if let Err(e) = run.remote.write(AGENT_TOML, &old) {
        cleanup.push(format!("agent.toml: {e}"));
    }
    if let Err(e) = run.sh("rm -rf \"$1\"", &[&map_dir]) {
        cleanup.push(format!("map folder: {e}"));
    }
    if let Err(e) = run.sh("rm -rf \"$1\"", &[&missions_dir]) {
        cleanup.push(format!("mission folder: {e}"));
    }
    if let Err(e) = run.sh("rm -rf \"$1\"", &[&format!("{profile}/{STORE_DIR}")]) {
        cleanup.push(format!("store folder: {e}"));
    }
    println!("== containers, image and host folder removed; agent.toml put back as found");
    if !cache_was_empty {
        println!("   the build cache was not empty before the run; it was left as it is");
    }
    match (result, cleanup.is_empty()) {
        (r, true) => r,
        (Ok(()), false) => Err(format!("not put back: {}", cleanup.join("; "))),
        (Err(e), false) => Err(format!("{e}; not put back: {}", cleanup.join("; "))),
    }
}

/// `old` with `[transport] map_path` set to `map`, every other key kept.
pub(crate) fn with_map_path(old: &str, map: &str) -> Result<String, String> {
    let mut table: toml::Table =
        toml::from_str(old).map_err(|e| format!("agent.toml on the target: {e}"))?;
    let t = table
        .entry("transport")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or("agent.toml on the target: transport is not a table")?;
    t.insert("map_path".into(), toml::Value::String(map.into()));
    toml::to_string(&table).map_err(|e| e.to_string())
}

/// Build `nanoprobe-sidecar` as a static Linux program, with zig as the C
/// compiler of the bundled SQLite (mise.toml, `sidecar-linux`).
pub(crate) fn build_sidecar(repository: &Path) -> Result<PathBuf, String> {
    let tools = repository.join("tools");
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args([
            "build",
            "--release",
            "--target",
            "x86_64-unknown-linux-musl",
            "-p",
            "nanoprobe-api",
            "--bin",
            "nanoprobe-sidecar",
            "--target-dir",
        ])
        .arg(repository.join("target/linux"))
        .env("CC_x86_64_unknown_linux_musl", tools.join("zigcc-musl.sh"))
        .env("AR_x86_64_unknown_linux_musl", tools.join("zigar.sh"))
        .current_dir(repository)
        .status()
        .map_err(|e| format!("could not run cargo: {e}"))?;
    if !status.success() {
        return Err("the sidecar's Linux build failed; it needs zig (`mise install`)".into());
    }
    Ok(repository.join("target/linux/x86_64-unknown-linux-musl/release/nanoprobe-sidecar"))
}

#[allow(clippy::too_many_arguments)]
fn with_map(
    repository: &Path,
    run: &Run,
    host: &Host,
    name: &str,
    part: &str,
    shell: &[u8],
    template: Option<&[u8]>,
    probe: &Path,
    sidecar: &Path,
    profile: &str,
    map_dir: &str,
    dir: &str,
    results: &mut Value,
) -> Result<(), String> {
    println!("== restart, the mapped file in {MAP_DIR}");
    crate::restart(name)?;
    // The campaign-mission part keeps the boot mission DCS starts with.
    if part != "campaign-mission" {
        println!("== load a fresh shell mission");
        crate::live::load(&run.remote, "np-shell.miz", shell)?;
    }
    // `[missions]`: the mission files, the folder named as DCS opens it
    // (spec/config.md). The shell part saves the committed Caucasus mission
    // as `Caucasus.miz`; the other parts use the S17 shell mission as
    // `Caucasus.miz`. Every activation writes its play copy under
    // `.nanoprobe/`.
    if part == "shell" {
        for (file, bytes) in crate::shell_live::templates() {
            run.remote.write(&format!("{MISSIONS_DIR}/{file}"), bytes)?;
        }
    } else if part == "campaign-mission" {
        run.remote.write(
            &format!(
                "{MISSIONS_DIR}/{}",
                crate::shell_live::campaign_mission::OPERATOR_FILE
            ),
            crate::shell_live::campaign_mission::operator_file(),
        )?;
    } else {
        run.remote
            .write(&format!("{MISSIONS_DIR}/Caucasus.miz"), shell)?;
    }
    let dcs_missions = format!(
        "Z:{}",
        format!("{profile}/{MISSIONS_DIR}").replace('/', "\\")
    );
    let shell_path = format!("{dcs_missions}\\Caucasus.miz");
    results["mission_template_path"] = json!(shell_path);
    if part != "campaign-mission" {
        // The points must be on land, or a ground group does not drive.
        let surface = run.eval(
            "server",
            "s17-surface",
            &format!(
                "local out = {{}}\nfor i, p in ipairs({{{}}}) do out[i] = land.getSurfaceType({{ x = p[1], y = p[2] }}) end\nreturn out\n",
                HELLO_POINTS.iter().map(|(x, z)| format!("{{{x}, {z}}}")).collect::<Vec<_>>().join(", ")
            ),
            60,
        )?;
        results["surface"] = surface.clone();
        // land.SurfaceType: LAND 1, SHALLOW_WATER 2, WATER 3, ROAD 4, RUNWAY 5.
        if surface
            .as_array()
            .is_none_or(|a| a.iter().any(|v| !matches!(v.as_u64(), Some(1 | 4 | 5))))
        {
            return Err(format!(
                "a hello point is not on land: surface types {surface}"
            ));
        }
    }

    let uid = run.sh("id -u; id -g", &[])?;
    let uid = String::from_utf8_lossy(&uid)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(":");
    // Why the map file is not in /dev/shm: the game container's IPC
    // namespace is its own unless it is `shareable`.
    results["ipc_mode"] = json!(host.text(
        "docker inspect -f '{{.HostConfig.IpcMode}}' \"$1\"",
        &[&host.container]
    )?);
    let host_map = host.host_path(map_dir)?;
    let host_token = host.host_path(&run.remote.full_path(TOKEN))?;
    let host_missions = host.host_path(&format!("{profile}/{MISSIONS_DIR}"))?;
    // The shell part restarts the sidecar with DCS, and players-in-world
    // restarts its container: its store must outlive the container's tmpfs.
    let keeps_store = part == "shell" || part == "players-in-world" || part == "campaign-mission";
    let host_store = if keeps_store {
        let store_dir = format!("{profile}/{STORE_DIR}");
        run.sh("mkdir -p \"$1\" && chmod 700 \"$1\"", &[&store_dir])?;
        host.host_path(&store_dir)?
    } else {
        String::new()
    };
    let port = run_port(run)?;
    host.sh("rm -rf \"$1\" && mkdir -m 755 \"$1\"", &[dir], b"")?;
    upload(
        host,
        dir,
        "nanoprobe-sidecar",
        &std::fs::read(sidecar).map_err(|e| e.to_string())?,
        "755",
    )?;
    upload(
        host,
        dir,
        "conformance-probe",
        &std::fs::read(probe).map_err(|e| e.to_string())?,
        "755",
    )?;
    let dockerfile = std::fs::read(repository.join("deploy/Dockerfile"))
        .map_err(|e| format!("deploy/Dockerfile: {e}"))?;
    upload(host, dir, "Dockerfile", &dockerfile, "644")?;
    println!("== docker build {IMAGE}");
    host.sh(
        "docker build -q -t \"$1\" \"$2\" >/dev/null",
        &[IMAGE, dir],
        b"",
    )?;
    let common = |c: &str| {
        format!(
            "docker run -d --name {c} --network container:\"$1\" --user \"$2\" \
             -v \"$3\":/nanoprobe-shm -v \"$4\":/etc/nanoprobe/agent-token:ro"
        )
    };
    let args = [
        host.container.as_str(),
        uid.as_str(),
        host_map.as_str(),
        host_token.as_str(),
        dir,
    ];

    if part == "all" || part == "conformance" {
        println!("== conformance-probe in the sidecar's image");
        let (x, z) = HELLO_POINTS[0];
        host.sh(
            &format!(
                "{} -v \"$5/conformance-probe\":/conformance-probe:ro --entrypoint /conformance-probe {IMAGE} \
                 --map /nanoprobe-shm/nanoprobe.map --port {port} --token-file /etc/nanoprobe/agent-token \
                 --unit-type M-113 --spawn {x},{z} --patience 1500 --mission \"$6\" --seconds {LIMIT_S} >/dev/null",
                common(PROBE_C)
            ),
            &[args[0], args[1], args[2], args[3], args[4], &shell_path],
            b"",
        )?;
        let deadline = Instant::now() + Duration::from_secs(LIMIT_S + 60);
        let lines = loop {
            let logs = host.sh("docker logs \"$1\" 2>/dev/null || true", &[PROBE_C], b"")?;
            let lines = link::parse_lines(&logs);
            if lines
                .iter()
                .any(|l| l["ev"] == "verdict" || l["ev"] == "error")
            {
                break lines;
            }
            if host.text("docker inspect -f '{{.State.Running}}' \"$1\"", &[PROBE_C])? != "true" {
                break lines;
            }
            if Instant::now() > deadline {
                return Err("conformance-probe gave no verdict in time".into());
            }
            hold(run)?;
        };
        for l in lines.iter().filter(|l| l["ev"] == "check") {
            println!(
                "   {} {}",
                if l["ok"] == json!(true) {
                    "ok  "
                } else {
                    "FAIL"
                },
                l["name"]
            );
        }
        let verdict = lines.iter().find(|l| l["ev"] == "verdict").cloned();
        results["conformance"] = json!({
            "pass": verdict.as_ref().is_some_and(|v| {
                v["pass"] == json!(true)
                    && v["mispredicted"] == json!(0)
                    && v["checks"].as_u64().is_some_and(|n| n >= 9)
                    && v["passed"] == v["checks"]
            }),
            "verdict": verdict,
            "checks": lines.iter().filter(|l| l["ev"] == "check").collect::<Vec<_>>(),
            "error": lines.iter().find(|l| l["ev"] == "error"),
        });
        host.sh(
            "docker rm -f \"$1\" >/dev/null 2>&1 || true",
            &[PROBE_C],
            b"",
        )?;
        // The suite loaded the shell again; start from a fresh one for the
        // hellos too.
        if part == "all" {
            crate::live::load(&run.remote, "np-shell.miz", shell)?;
        }
    }

    if part == "all"
        || part == "hello"
        || part == "shell"
        || part == "campaign-mission"
        || ONE_API_PART.contains(&part)
    {
        let token: String = (0..4)
            .map(|_| format!("{:016x}", nanoprobe_transport::random_nonzero()))
            .collect();
        let hash = hex(&Sha256::digest(token.as_bytes()));
        let tokens =
            format!("[[token]]\nname = \"xtask-hello\"\nrole = \"admin\"\nsha256 = \"{hash}\"\n");
        upload(host, dir, "tokens.toml", tokens.as_bytes(), "644")?;
        let toml = format!(
            "[agent]\nmap_path = \"/nanoprobe-shm/nanoprobe.map\"\nhandshake = \"127.0.0.1:{port}\"\n\
             token_path = \"/etc/nanoprobe/agent-token\"\n\n[api]\nlisten = \"0.0.0.0:{API_PORT}\"\n\
             tokens_path = \"/etc/nanoprobe/tokens.toml\"\nlease_ttl_s = {LEASE_TTL_S}\n\n[store]\ndir = \"/var/lib/nanoprobe/campaigns\"\n\n\
             [missions]\ndir = \"/missions\"\ndcs_dir = '{dcs_missions}'\ntemplate_dirs = [\"{own}\"]\n\n\
             [health]\nheartbeat_stale_s = {stale}\n",
            stale = crate::shell_live::HEARTBEAT_STALE_S,
            own = crate::shell_live::TEMPLATE_DIR,
        );
        upload(host, dir, "sidecar.toml", toml.as_bytes(), "644")?;
        println!("== nanoprobe-sidecar in its container");
        host.sh(
            &format!(
                "{} -v \"$5/sidecar.toml\":/etc/nanoprobe/sidecar.toml:ro -v \"$5/tokens.toml\":/etc/nanoprobe/tokens.toml:ro \
                 -v \"$6\":/missions:{mode} {restart} {store} {IMAGE} >/dev/null",
                common(SIDECAR_C),
                store = if keeps_store {
                    "-v \"$7\":/var/lib/nanoprobe".to_owned()
                } else {
                    format!(
                        "--tmpfs /var/lib/nanoprobe:rw,size=64m,uid={u},gid={g},mode=0700",
                        u = uid.split(':').next().unwrap_or("0"),
                        g = uid.split(':').nth(1).unwrap_or("0"),
                    )
                },
                // Every activation writes its shell under the folder. The
                // shell part also keeps the sidecar across the DCS restarts
                // it makes.
                mode = "rw",
                restart = if part == "shell" || part == "campaign-mission" {
                    "--restart on-failure"
                } else {
                    ""
                },
            ),
            &[args[0], args[1], args[2], args[3], args[4], &host_missions, &host_store],
            b"",
        )?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let logs = host.text("docker logs \"$1\" 2>&1 || true", &[SIDECAR_C])?;
            if logs.contains("listening on") {
                println!("   {}", logs.lines().next().unwrap_or(""));
                break;
            }
            if Instant::now() > deadline {
                return Err(format!("the sidecar did not listen within 60 s: {logs}"));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let ip = host
            .text("docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' \"$1\"", &[&host.container])?
            .split_whitespace()
            .next()
            .ok_or("the game container has no address")?
            .to_owned();
        let local = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_err(|e| e.to_string())?
            .port();
        let mut forward = Forward::start(&host.ssh, local, &ip, API_PORT)?;
        let endpoint = format!("http://127.0.0.1:{local}");
        if ONE_API_PART.contains(&part) {
            let r = match part {
                "template" => crate::shell_live::template::drive(run, &endpoint, &token, results),
                "static-template" => {
                    crate::shell_live::static_template::drive(run, &endpoint, &token, results)
                }
                "static-replace" => {
                    crate::shell_live::static_replace::drive(run, &endpoint, &token, results)
                }
                "drawing-layers" => {
                    crate::shell_live::drawing_layers::drive(run, &endpoint, &token, results)
                }
                "typed-shapes" => {
                    crate::shell_live::typed_shapes::drive(run, &endpoint, &token, results)
                }
                "mission-content" => {
                    crate::shell_live::mission_content::drive(run, &endpoint, &token, results)
                }
                "template-heliport" => crate::shell_live::template_heliport::drive(
                    run,
                    &endpoint,
                    &token,
                    template.ok_or("template-heliport needs --file")?,
                    results,
                ),
                "players-in-world" => crate::shell_live::players_in_world::drive(
                    run,
                    &endpoint,
                    &token,
                    &|| {
                        host.sh("docker restart -t 20 \"$1\" >/dev/null", &[SIDECAR_C], b"")?;
                        let deadline = Instant::now() + Duration::from_secs(60);
                        loop {
                            let logs = host.text(
                                "docker logs --since 70s \"$1\" 2>&1 || true",
                                &[SIDECAR_C],
                            )?;
                            if logs.matches("listening on").count() >= 1 {
                                return Ok(());
                            }
                            if Instant::now() > deadline {
                                return Err(format!(
                                    "the sidecar did not listen again within 60 s: {logs}"
                                ));
                            }
                            std::thread::sleep(Duration::from_secs(1));
                        }
                    },
                    results,
                ),
                _ => crate::shell_live::payload_preset::drive(run, &endpoint, &token, results),
            };
            results["sidecar_logs"] =
                json!(host.text("docker logs --tail 3000 \"$1\" 2>&1 || true", &[SIDECAR_C])?);
            forward.stop();
            host.sh("docker stop -t 20 \"$1\" >/dev/null", &[SIDECAR_C], b"")?;
            results["sidecar"] = json!({
                "exit_code_after_stop": host.text("docker inspect -f '{{.State.ExitCode}}' \"$1\"", &[SIDECAR_C])?,
            });
            return r;
        }
        if part == "campaign-mission" {
            let r = crate::shell_live::campaign_mission::drive(
                run,
                &endpoint,
                &token,
                || crate::restart(name).map(|_| ()),
                || run.remote.players(),
                results,
            );
            results["sidecar_logs"] =
                json!(host.text("docker logs --tail 400 \"$1\" 2>&1 || true", &[SIDECAR_C])?);
            forward.stop();
            host.sh("docker stop -t 20 \"$1\" >/dev/null", &[SIDECAR_C], b"")?;
            results["sidecar"] = json!({
                "exit_code_after_stop": host.text("docker inspect -f '{{.State.ExitCode}}' \"$1\"", &[SIDECAR_C])?,
                "restarts": host.text("docker inspect -f '{{.RestartCount}}' \"$1\"", &[SIDECAR_C])?,
            });
            return r;
        }
        if part == "shell" {
            let container = host.container.clone();
            let r = crate::shell_live::drive(
                run,
                &endpoint,
                &token,
                template,
                || run.remote.players(),
                || crate::restart(name).map(|_| ()),
                || {
                    host.text(
                        // The bracket keeps the pattern from matching this
                        // shell's own command line, which pkill would kill.
                        "docker exec \"$1\" sh -c 'pkill -9 -f \"[D]CS_server.exe\"; echo killed'",
                        &[&container],
                    )
                },
                results,
            );
            results["sidecar_logs"] =
                json!(host.text("docker logs --tail 200 \"$1\" 2>&1 || true", &[SIDECAR_C])?);
            forward.stop();
            host.sh("docker stop -t 20 \"$1\" >/dev/null", &[SIDECAR_C], b"")?;
            results["sidecar"] = json!({
                "exit_code_after_stop": host.text("docker inspect -f '{{.State.ExitCode}}' \"$1\"", &[SIDECAR_C])?,
                "restarts": host.text("docker inspect -f '{{.RestartCount}}' \"$1\"", &[SIDECAR_C])?,
            });
            return r;
        }
        let hellos: [(&str, Vec<String>); 2] = [
            (
                "hello_rust",
                vec![
                    std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()),
                    "run".into(),
                    "-q".into(),
                    "-p".into(),
                    "nanoprobe-hello".into(),
                    "--bin".into(),
                    "hello-campaign".into(),
                    "--".into(),
                    endpoint.clone(),
                ],
            ),
            (
                "hello_python",
                vec![
                    "mise".into(),
                    "run".into(),
                    "hello-python".into(),
                    "--".into(),
                    endpoint.clone(),
                ],
            ),
        ];
        for (key, argv) in hellos {
            println!("== {key}");
            let out = run.folder.join(format!("{key}.out"));
            let file = std::fs::File::create(&out).map_err(|e| e.to_string())?;
            let mut child: Child = Command::new(&argv[0])
                .args(&argv[1..])
                .current_dir(repository)
                .env("NANOPROBE_TOKEN", &token)
                .stdin(Stdio::null())
                .stdout(file.try_clone().map_err(|e| e.to_string())?)
                .stderr(file)
                .spawn()
                .map_err(|e| format!("{key}: {e}"))?;
            let deadline = Instant::now() + Duration::from_secs(LIMIT_S);
            let status = loop {
                if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                    break Some(s);
                }
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                if let Err(e) = hold(run) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
            };
            let text = std::fs::read_to_string(&out).unwrap_or_default();
            for l in text.lines() {
                println!("   {l}");
            }
            // The activation loaded the campaign's mission: after the
            // campaign's line the hello saw DCS loading.
            let mission_loaded = text
                .split_once("\ncampaign ")
                .is_some_and(|(_, after)| after.contains("sim Loading"));
            let materialized_after_load = materialized_after_load(&text);
            results[key] = json!({
                "pass": status.is_some_and(|s| s.success())
                    && mission_loaded
                    && materialized_after_load,
                "mission_loaded": mission_loaded,
                "materialized_after_load": materialized_after_load,
                "exit": status.and_then(|s| s.code()),
                "done": text.lines().find(|l| l.contains("hello campaign done")),
            });
        }
        // At least one activation wrote a play copy of `Caucasus.miz` under
        // `.nanoprobe/a/` or `.nanoprobe/b/`. This does not show that every
        // hello did, or that DCS loaded it.
        let copies = host.text(
            "ls \"$1/.nanoprobe/a\" \"$1/.nanoprobe/b\" 2>&1 || true",
            &[&host_missions],
        )?;
        let copy_written = copies.lines().any(is_play_copy_name);
        results["hello_play_copy_written"] = json!({ "pass": copy_written, "listing": copies });
        forward.stop();
        let health = host.text(
            "docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{end}}' \"$1\"",
            &[SIDECAR_C],
        )?;
        results["sidecar"] = json!({ "docker_health": health });
        // A clean stop: SIGTERM, and the sidecar's exit code.
        host.sh("docker stop -t 20 \"$1\" >/dev/null", &[SIDECAR_C], b"")?;
        let exit = host.text(
            "docker inspect -f '{{.State.ExitCode}}' \"$1\"",
            &[SIDECAR_C],
        )?;
        results["sidecar"]["exit_code_after_stop"] = json!(exit);
    }
    Ok(())
}

/// Whether `name` is the hello campaign's mission file, as a play copy
/// carries it.
fn is_play_copy_name(name: &str) -> bool {
    name.trim() == "Caucasus.miz"
}

/// Whether a hello's group materialized once, and only after DCS began
/// loading the campaign's mission: no `is Materializing` between the
/// campaign's line and the first `sim Loading`, and one after it.
fn materialized_after_load(text: &str) -> bool {
    let Some((_, after)) = text.split_once("\ncampaign ") else {
        return false;
    };
    let Some((before, loaded)) = after.split_once("sim Loading") else {
        return false;
    };
    let count = |t: &str| t.to_lowercase().matches("is materializing").count();
    count(before) == 0 && count(loaded) == 1
}

pub(crate) use crate::ssh::Forward;

/// Hold the simulation running for [`HOLD_S`] model seconds, or until a
/// mission load starts model time again: a campaign's activation loads its
/// mission while a hello runs.
fn hold(run: &Run) -> Result<(), String> {
    let source = format!(
        "local E = ...\n\
         local t0 = DCS.getModelTime()\n\
         return E.wait(function()\n  \
           local m = DCS.getModelTime()\n  \
           if m - t0 >= {HOLD_S} or m < t0 then return 'done' end\n\
         end, {}, 'running')\n",
        HOLD_S * 4.0 + 60.0
    );
    run.eval(
        "hook",
        "s17-hold",
        &source,
        crate::sampling::live::hold_timeout(HOLD_S),
    )?;
    Ok(())
}

pub(crate) fn upload(
    host: &Host,
    dir: &str,
    name: &str,
    bytes: &[u8],
    mode: &str,
) -> Result<(), String> {
    host.sh(
        "cat > \"$1/$2.partial\" && chmod \"$3\" \"$1/$2.partial\" && mv -f \"$1/$2.partial\" \"$1/$2\"",
        &[dir, name, mode],
        bytes,
    )
    .map(|_| ())
}

/// Which code ran: `git describe --always --dirty` of the repository.
pub(crate) fn tree(repository: &Path) -> String {
    Command::new("git")
        .args(["describe", "--always", "--dirty"])
        .current_dir(repository)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn run_port(run: &Run) -> Result<u16, String> {
    run.link_args()[1]
        .parse()
        .map_err(|e| format!("agent port: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository;

    /// The pair after `prefix` on the first line of `text` that starts with
    /// it, such as `START = (-290_000.0, 680_000.0)`.
    fn pair(text: &str, prefix: &str) -> (f64, f64) {
        let line = text
            .lines()
            .map(str::trim_start)
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no line starts with {prefix:?}"));
        let inner = line
            .split_once('=')
            .and_then(|(_, r)| r.split_once('('))
            .and_then(|(_, r)| r.split_once(')'))
            .map(|(i, _)| i.replace('_', ""))
            .unwrap_or_else(|| panic!("no pair in {line:?}"));
        let (x, z) = inner.split_once(',').expect("two numbers");
        (x.trim().parse().expect("x"), z.trim().parse().expect("z"))
    }

    #[test]
    fn the_hello_programs_and_the_probe_use_the_hello_points() {
        let root = repository();
        let read = |p: &str| std::fs::read_to_string(root.join(p)).expect(p);
        let rust = read("examples/hello-rust/src/lib.rs");
        let python = read("examples/hello-python/hello.py");
        let kotlin = read("examples/hello-kotlin/src/main/kotlin/Hello.kt");
        let probe = read("crates/fake-agent/src/bin/conformance-probe.rs");
        assert_eq!(pair(&rust, "const START"), HELLO_POINTS[0]);
        assert_eq!(pair(&rust, "const END"), HELLO_POINTS[1]);
        assert_eq!(pair(&python, "START ="), HELLO_POINTS[0]);
        assert_eq!(pair(&python, "END ="), HELLO_POINTS[1]);
        assert_eq!(pair(&kotlin, "val START ="), HELLO_POINTS[0]);
        assert_eq!(pair(&kotlin, "val END ="), HELLO_POINTS[1]);
        assert_eq!(pair(&probe, "None =>"), HELLO_POINTS[0]);
    }

    #[test]
    fn play_copy_names_are_recognized() {
        assert!(is_play_copy_name("Caucasus.miz\n"));
        assert!(!is_play_copy_name("3.b.miz"));
        assert!(!is_play_copy_name("Caucasus.miz.tmp"));
    }

    #[test]
    fn a_group_materializes_once_after_the_load() {
        let ok =
            "x\ncampaign 1\ngroup 1 units\nevent 5: sim Loading on ``\ngroup 1 is Materializing\n";
        assert!(materialized_after_load(ok));
        let early = "x\ncampaign 1\ngroup 1 is Materializing\nevent 5: sim Loading on ``\ngroup 1 is Materializing\n";
        assert!(!materialized_after_load(early));
        assert!(!materialized_after_load(
            "x\ncampaign 1\ngroup 1 is Materializing\n"
        ));
    }

    #[test]
    fn map_path_is_set_and_other_keys_kept() {
        let out = with_map_path(
            "[transport]\nmap_path = 'Z:\\dev\\shm\\a.map'\nport = 47310\n[lua]\nraw = true\n",
            "Z:\\x\\nanoprobe.map",
        )
        .expect("toml");
        let t: toml::Table = toml::from_str(&out).expect("parse");
        assert_eq!(
            t["transport"]["map_path"].as_str(),
            Some("Z:\\x\\nanoprobe.map")
        );
        assert_eq!(t["transport"]["port"].as_integer(), Some(47310));
        assert_eq!(t["lua"]["raw"].as_bool(), Some(true));
    }
}
