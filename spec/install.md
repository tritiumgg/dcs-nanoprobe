# Install layout

Everything the platform installs lives in one DCS Saved Games profile, `<profile>`, the
folder `lfs.writedir()` returns. Nothing goes into the DCS install.

```
<profile>/Scripts/Hooks/nanoprobe-hook.lua   loader; the same file in every version
<profile>/Config/autoexec.cfg                one block merged in by install
<profile>/nanoprobe/manifest.txt             which version is active
<profile>/nanoprobe/install.txt              folders the install created
<profile>/nanoprobe/running.txt              the build the running hook loaded
<profile>/nanoprobe/agent.toml               the agent's settings (spec/config.md)
<profile>/nanoprobe/token                    the handshake token (spec/config.md)
<profile>/nanoprobe/disable                  kill switch, created by hand or by a tool
<profile>/nanoprobe/reload                   shim reload request, created by a tool
<profile>/nanoprobe/logs/                    JSON-lines logs (spec/log.md), and crash.log
<profile>/nanoprobe/versions/<build>/
    nanoprobe_agent_<build>.dll              the agent DLL
    lua/hook.lua                             the hook body the loader runs
    lua/log.lua                              the Lua log writer
    lua/shim.lua                             the shim, run in the server state
    SHA256SUMS                               sha256 of every other file in the folder
```

`SHA256SUMS` holds one `<sha256>  <path>` line per file, sorted by path. `<build>` is
the first 16 hex digits of the SHA-256 of that text with the DLL listed as `agent.dll`,
so it changes when any file in the version changes. The DLL carries the build in its
name because Windows does not let a loaded DLL be overwritten.

## Manifest

`manifest.txt` is ASCII lines of `key=value`:

```
active=<build>
previous=<build>
```

`previous` is absent after the first install. The loader reads only `active`.

## Operations

- **Deploy** writes the version folder (skipped when it exists and its checksums match),
  the loader, and the manifest, in that order. The old `active` becomes `previous`, and
  every version folder other than the two named, and the one `running.txt` names, is
  removed. The hook writes `running.txt` (`build=<build>`) when it starts, so the folder
  of a DLL that is still loaded stays after shim reloads of later deploys. Deploying the active
  version again changes nothing.
- **Rollback** swaps `active` and `previous`. It refuses when there is no `previous`.
- **Undeploy** removes the `autoexec.cfg` block (below), the loader, the `nanoprobe`
  folder, and each folder listed in `install.txt`, deepest first, if it is empty.
  `install.txt` lists, one per line and relative to `<profile>`, the folders on the
  loader's path that did not exist before the first deploy, and `Config` when install
  created it. The `nanoprobe` folder is the platform's: it goes whole, whenever it was
  made and with what an administrator put in it, a mission folder kept there (such as
  `nanoprobe/missions/`) with its mission files and play copies included.
  Apart from that folder, the profile after undeploy is as it was before the first
  deploy. Campaign missions kept through an uninstall need a mission folder
  (`[missions] dir`) in the profile outside `nanoprobe/`; template files go in a folder
  that `template_dirs` lists (spec/config.md).
- **Install**, the release's `nanoprobe install`, is deploy, then the token (as
  "Development only" describes for deploy), then the `autoexec.cfg` merge. Running it
  again with the same release changes nothing. **Uninstall** is undeploy.

## autoexec.cfg

DCS runs `<profile>/Config/autoexec.cfg` at start in its `config` state, as plain Lua
(ED-CODE). Its `net.allow_unsafe_api` and `net.allow_dostring_in` keys gate
`net.dostring_in` (LIVE, docs/results/2026-11-11-first-dll-and-spikes.md, E2). Install
appends one block that adds `userhooks` to the first and `server` to the second when
the file runs, and keeps every name earlier lines put there:

```lua
-- nanoprobe: begin. `nanoprobe uninstall` removes this block.
do
  local function allow(list, name)
    if type(list) ~= 'table' then list = {} end
    for i = 1, #list do
      if list[i] == name then return list end
    end
    list[#list + 1] = name
    return list
  end
  net.allow_unsafe_api = allow(net.allow_unsafe_api, 'userhooks')
  net.allow_dostring_in = allow(net.allow_dostring_in, 'server')
end
-- nanoprobe: end
```

With the keys set, the hook reaches `server` and the sandboxed mission environment does
not (LIVE, E2, with the two keys assigned as plain lists). That the block's form has the
same effect is UNVERIFIED until the release's acceptance run.

The begin line carries `[new file]` when install created the file, and `[added line
break]` when install added a line break before the block because the file did not end
with one. Uninstall removes the block, the line break it added, and the file if it
created it and nothing else is left. Every other byte of the file stays as it was. An
edited block, or a begin line without an end line, is refused by both and left for the
user. The tools handle the file's bytes only to find and cut the block. `doctor` reports
the block, and each later assignment to either key that drops the name the platform
needs or that it cannot read, by line number and key, and nothing else from the file.

## Release

A release is three archives (Windows, Linux and macOS), the API schema, and
`SHA256SUMS` over the five files. A pushed tag `v<version>` builds them on one Linux
runner of GitHub Actions with `mise run package` (`tools/stage-release.sh`,
cross-building the Windows files with `cargo-xwin` and the macOS fake sidecar with
`cargo-zigbuild`), which a developer also runs on macOS or Linux, and publishes them as the
release with the version's section of `docs/release-notes.md` in the tagged commit
(`.github/workflows/release.yml`). A manual run of the workflow builds the same files
without releasing them; the 0.1 acceptance run, once before the 0.1 tag, tests those
(docs/acceptance.md). The tag's build is a rebuild, not the same bytes: the archives
keep file times, and cargo-xwin downloads Microsoft's current MSVC CRT and Windows SDK
when it builds, so two builds can link different versions of them. docs/releasing.md
says how to check that the tagged commit differs from a tested dry run's only in files
the release build does not read. The schema
is `nanoprobe-<version>-schema.tar.gz`, one folder `nanoprobe-<version>-schema/` with
`buf.yaml`, `LICENSE` and `proto/`, and `nanoprobe-<version>-schema.binpb`, the file
descriptor set `buf build` makes of it, with its imports and comments. Users generate
client code from them (docs/api-clients.md). The GitHub release is the only place
they are published. Each archive holds one folder,
`nanoprobe-<version>-<platform>/`, where `<platform>` is `windows-x86_64`,
`linux-x86_64` or `macos-universal`:

```
nanoprobe[.exe]                 Windows and Linux: doctor, install, uninstall, inspect,
                                top, watch, restore
nanoprobe-sidecar[.exe]         Windows and Linux: the sidecar (spec/config.md)
nanoprobe-fake-sidecar[.exe]    the API over a simulated DCS, for controller development
install.cmd, uninstall.cmd      Windows only: run the program on a double click
install.sh, uninstall.sh        Linux only: run the program with their arguments
README.txt                      what the folder holds and the first steps
sidecar.toml                    Windows only: an example for a sidecar beside DCS
deploy/                         Linux only: the repository's deploy/ folder
LICENSE
README.md, docs/, spec/,        the documents tools/release/docs.txt lists, at their
skills/nanoprobe/               repository paths
payload/nanoprobe-hook.lua      Windows and Linux: the loader
payload/nanoprobe_agent.dll     Windows and Linux: the agent DLL
payload/lua/hook.lua, log.lua,  Windows and Linux: the version's Lua
  shim.lua
```

The macOS archive holds only the fake sidecar, `README.txt`, `LICENSE` and the
documents: no DCS server runs on macOS. Its `nanoprobe-fake-sidecar` is one universal
program of an arm64 and an x86_64 build, each for macOS 11 and later and loading only
`/usr/lib/libSystem.B.dylib` and `/usr/lib/libiconv.2.dylib`. zig links it against the
macOS library stubs zig ships; no macOS SDK is downloaded. The arm64 build carries the
ad-hoc signature its linker writes, which macOS needs to run it; the program has no
Developer ID signature and is not notarized, so macOS refuses it after a browser
download until the user allows it (docs/install.md). The macOS build alone is built
without debug information: its debug map names every object file the linker read by
its absolute path, the toolchain's under the builder's home folder, and the path
remapping does not reach it. The fake sidecar needs no line tables, since crash
records are the agent's. The Windows and Linux programs keep their line tables.

The documents are the files `tools/release/docs.txt` names, the same bytes in every
archive. Each is the repository's file with its Markdown links rewritten
(`tools/release-links.awk`): a relative link to a file the archive holds, or to a
folder that holds one, stays as written; any other relative link names the file at the
release's tag, `https://github.com/tritiumgg/dcs-nanoprobe/blob/v<version>/<path>`; and
a link to the repository's `main` branch names the tag instead, so a copy of the
release's skill matches the release. The archive test checks that each relative link
resolves inside the archive's folder, and that each link of a source document, and each
link to the tag in a copy, names a path git tracks.

`install.sh` and `uninstall.sh` run `nanoprobe install` and `nanoprobe uninstall` with
the program beside them, and pass on every argument and the program's exit code.
`deploy/` holds the sidecar's `Dockerfile`, a compose overlay and an example
`sidecar.toml` for a DCS server in a container. The image is built from the archive's
`nanoprobe-sidecar`, where it runs; no image is published. Each example `sidecar.toml`
is one the sidecar accepts once its placeholders are replaced. The Windows archive's
`README.txt` and `sidecar.toml` end their lines with CR LF.

No file in an archive holds a path of the machine that built it: the builds map the
checkout, cargo's registry and the toolchain to `nanoprobe`, `cargo` and `rust`
(`tools/remap.sh`), and the archive test fails on the builder's home folder, and on
the start of any macOS or Linux home folder path or rustup's folder name in a file.

The agent's PDB is not released: the linker writes into it the absolute path of every
object file and library it read. `mise run package` keeps it with the DLL it belongs
to in `dist/private/<signature>/` as `nanoprobe.dll` and `nanoprobe.pdb`, outside
`SHA256SUMS`, where `<signature>` is the GUID and age a crash record's `pdb` names
("Agent"). The archive test fails when a PDB is among the release's files, or when the
kept PDB is not the released DLL's. A later run adds its own folder. The release
workflow keeps the folder as the workflow artifact `agent-symbols-<commit>` for 14 days,
never as a release file; the maintainer copies it into `dist/private/`
(docs/releasing.md). The maintainer keeps these folders to turn the agent's crash
records into function names: copied into `target/symbols/`, a folder is where
`cargo xtask symbolize` looks for the record's build.

The sidecar is not installed: the user runs it from the unpacked folder or from the
image, with a `sidecar.toml` of their own. `nanoprobe install` and `uninstall` write no
`sidecar.toml`, and place and remove nothing of the sidecar: its stores are in its own
folder (spec/config.md) and stay. The exception is a folder the user puts
inside `<profile>/nanoprobe`, the mission folder included, which undeploy removes with
the rest.

The platforms are `windows-x86_64` (a zip) and `linux-x86_64` (a tar.gz whose three
programs are static). The payload is the same in both: a Linux server runs DCS under Wine.
`nanoprobe install` reads `payload/` beside the program. It installs into the one DCS
profile it finds, or the one `--profile` names: a folder named `DCS` or `DCS.<branch>`
in `%USERPROFILE%\Saved Games` on Windows, or in `<prefix>/drive_c/users/*/Saved Games`
for a Wine prefix (`--wine-prefix`, `WINEPREFIX`, or `~/.wine`). On Linux and macOS,
install and uninstall run as the user who owns the profile folder and refuse to run as
another: DCS runs as that user and must read what install writes. On Windows the
folder's access list decides.

## Doctor

`nanoprobe doctor` checks an install from outside DCS and writes nothing. It prints one
line per check, marked `ok`, `fail` or `note`, and exits 0 when nothing failed, 1 when a
check failed, and 2 when it has no one profile to check: none found, or, without
`--profile`, none that holds the loader, or more than one with `--sidecar-config`. Without `--profile`
it checks every profile found, as install finds them, that holds the loader. It also checks
the mission files in the mission folder: `--missions DIR` names the folder the
sidecar's `[missions] dir` names, as the machine doctor runs on sees it, and defaults to
`Missions/nanoprobe` in the profile. Each `--mission NAME` names a mission file that
must be there.

`--sidecar-config FILE` names the sidecar's `sidecar.toml` (spec/config.md), for a
machine that sees the paths in it as the sidecar does: a sidecar that runs as a program
on the machine doctor runs on. Doctor reads the file as the sidecar does, and takes
`[missions] dir` and `template_dirs` from it. A sidecar serves one DCS: when
`--sidecar-config` is given and more than one profile holds the loader, doctor checks
nothing, asks for `--profile`, and exits 2. For a sidecar in a container the paths in
the file are the container's, so doctor is given the folders instead: `--missions DIR`,
and `--template-dir DIR` once for each folder `template_dirs` lists, as the machine
doctor runs on sees them. A folder given this way replaces the file's. Doctor prints no
token.

| Check | Fails when | A note when |
|---|---|---|
| Loader | it is missing | it differs from this release's |
| Kill switch | `nanoprobe/disable` exists | |
| Manifest and active version | no `active`; `SHA256SUMS` missing; a file missing, changed or unlisted; the folder's build does not match its `SHA256SUMS` | `previous` is not installed |
| Token and `agent.toml` | the token is missing or empty, or (Linux, macOS) owned by another user than the profile; `agent.toml` does not parse | |
| `Logs/dcs.log`, newest start | the newest start has no platform line and began after the loader was written; a platform `ERROR` line | no log; a newest start from before the install; the hook runs another build than `active` |
| `logs/hook.log` and `logs/shim.log`, newest start | an `error` record; a `capabilities` record with a name absent; no `hook loaded` record of the newest session and no `hook.log.1` | no shim record yet in that start; the start record rotated out; the newest start ran no hook, and the logs are not checked |
| `autoexec.cfg` | the block is edited or cut short; an assignment after the block, or anywhere without one, sets a list that lacks the needed name | no block; a value doctor cannot read |
| Mission files | no file for a `--mission`; a `.miz` that is over 16 MiB, whose `mission` or `warehouses` do not parse, that has no `theatre` member, or that places a platform name (the checks of spec/persistence.md, "The last good copy", other than the theater check and the parameter check, which apply only to a campaign); the mission folder does not read, except when `Missions/nanoprobe` is absent and neither `--missions` nor `--mission` is given | the folder holds no `.miz`; a `.miz` whose name `[missions] dir` does not allow (spec/config.md); no `Missions/nanoprobe` in the profile and no `--missions` or `--mission` |
| `sidecar.toml`, with `--sidecar-config` | the sidecar would refuse to start with the file: the file does not parse, it cannot read the agent's token file or the tokens file, or the listener is off loopback with no tokens file; the token it names is not the profile's; one of `[missions] dir` and `dcs_dir` is set without the other | `[missions] dir` is empty, and the mission files are then not checked; `template_dirs` is empty |
| Template folders, from `--template-dir` or the file | a folder does not resolve or is not a folder, so the sidecar allows no file in it; on Linux and macOS, every user can write in it | on Linux and macOS, its group can write in it |

A template folder's check reads the folder a symbolic link names, and only that
folder's own mode: not its parents', and not a Windows access list.

The newest start is the part of `dcs.log` after its last `=== Log opened UTC <time>`
line, which also says when it began (the log's modification time when there is no such
line). Its `session <id> build <build>` line names the hook's `hook loaded` record of that
session in `hook.log`; doctor reads the hook's records from there and the shim's from that
record's `wall` on, across each log and its `.1`. Without a `dcs.log` it reads them from
the last `hook loaded` record.

## Agent

The hook opens the DLL in its own state with `package.loadlib` and the absolute path,
checks that its ABI is the one the hook was written for, and calls `configure` with
`<profile>/nanoprobe/`. The first open in the process pins the DLL, so it stays loaded
until DCS exits. Opening again in the same state returns the same table.

`configure` opens `logs/agent.log` and registers a handler that appends one JSON line to
`logs/crash.log` for each native exception raised inside the DLL, or anywhere while an
agent call runs, eight at most per process. The handler records and passes the
exception on. Its `data` holds the exception code and address, `module+offset` for the
address and for each frame of the stack, the breadcrumb, and `pdb`: the GUID and age of
the PDB that symbolizes this build.

The hook then calls `start` with the DCS version. `start` reads `agent.toml` and the
token, creates and maps the transport file, writes its header, and listens for the
handshake (spec/transport.md). It runs once per process. A missing `agent.toml` is
every default; one that does not parse, or has an unknown key, stops `start`, and the
hook carries on without the link. Without a usable token the agent writes the file but
does not listen, and sets `NO_HANDSHAKE`.

On every `onSimulationFrame` the hook passes DCS real time, model time and
`DCS.getPause()` to the agent's pump. It tells the agent each lifecycle change:
`onMissionLoadBegin`, `onSimulationStart` and `onSimulationStop`.

### Shim

On every `onSimulationStart` the hook makes one `net.dostring_in('server', …)` call. The
first one in a process opens the DLL in the server state with `package.loadlib` and
runs the version's `lua/shim.lua` there, behind a guard, the global
`__nanoprobe_shim`, so that later calls only start it. The server state outlives
missions (LIVE, docs/results/2026-11-11-first-dll-and-spikes.md, E4), so the shim loads
once per process. Each start re-registers what a mission
load cleared.

The shim's chunk takes the agent's table, the install root, its own version folder
and the shim it replaces, and returns its own table. It refuses an agent of another
ABI.

**Shim reload.** When `<profile>/nanoprobe/reload` exists, the agent removes it and the
hook runs the `lua/shim.lua` of the version the manifest names as active, over the
loaded shim, and starts it. The new shim is given the old one and carries its state
on. The DLL stays the one loaded: a new DLL needs a DCS restart. A shim that raises
while it loads leaves the old one in place.

### Capabilities

The hook in the hook state and the shim in the server state each check, once, that
every DCS function and table the platform calls in that state is present, and write
the result as one `capabilities` record (spec/records.md, "Capabilities"). A missing
name is reported, not fatal.

## Kill switch

If `<profile>/nanoprobe/disable` exists when DCS starts, the loader runs nothing.

While the agent's link is open, the agent looks for the file on its system-call frame,
which comes at least once a second, also while a sidecar is attaching, or on every
second frame when frames are over a second apart and a sidecar is attached
(spec/transport.md, "Handshake"). When it appears the agent stores `DISABLED` in the
status block, sends the reason and a last `LIFECYCLE` record if a sidecar is attached,
closes the connection and the listener on that frame, and makes no further call. The
last `LIFECYCLE` passes the control queue's limit, and no `HELLO` follows it. If the
ring has no room for these records they are not sent, and the agent logs it; the
status block's `DISABLED` is the authority. Every
agent call but `status` then does nothing, and the hook stops all work. Without the
link, the hook looks for the file itself once a second of real time.

Either way the work stops within 2 s of the first frame after the file appears. No
frame runs while a mission loads (LIVE, docs/results/2026-11-11-server-gate.md), so a
file created during a load is seen after it.

## Development only

`cargo xtask deploy --dev` also installs these files in `<profile>`:

```
Scripts/Hooks/nanoprobe-dev.lua    the development mission loader
Scripts/Hooks/nanoprobe-eval.lua   the eval hook (spec/eval.md)
nanoprobe/dev/lua/prelude.lua      the prelude the eval hook sends to each state
nanoprobe/dev/lua/<name>.lua       every Lua file in lua/dev/lib/ and lua/scenarios/
nanoprobe/dev/missions/            missions the mission loader or a test session loads
nanoprobe/dev/link/                test programs and their output, written and removed
                                   by `cargo xtask link`
nanoprobe/dev/eval/in/             eval requests
nanoprobe/dev/eval/taken/          eval requests the hook has taken
nanoprobe/dev/eval/out/            eval results
```

`cargo xtask deploy --faults` builds the agent with its `faults` feature, which adds
fault injection (spec/faults.md), into `target/faults`, and installs that DLL as a new
version with its own build hash. A release never carries it, and `tools/checkdll.sh`
refuses it. A deploy without `--faults` installs the shipping DLL again.

Deploy also creates `nanoprobe/token` from 32 random bytes when there is none, readable
only by the profile's owner on Linux and macOS; on Windows the profile folder's access
list decides. When the target profile names a `map_path`, deploy sets that key in
`agent.toml`: it creates the file, or keeps every other key of the one there. It prints
neither file. `cargo xtask reload` requests a shim reload and waits for the hook's
answer.

A file is written only when its content differs, and a file in `nanoprobe/dev/lua/`
that the install does not hold is removed. The files are not part of the version and
do not change the build. A deploy without `--dev` removes both hooks and the
`nanoprobe/dev` folder, and undeploy removes both hooks. A release never carries them.
