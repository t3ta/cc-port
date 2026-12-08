use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::Path,
    process::Stdio,
    time::Duration,
};

use ccport_proxy::{ProviderId, PublicModelId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::{stage::SessionFiles, supervise::ProcessGroup};
use crate::diagnostic::{CliError, Output, Response, Result};

const STATE_FILE: &str = "auto-compact.json";
const MAX_EVENT: u64 = 64 * 1024;
const MAX_STATE: u64 = 8192;
const MAX_PENDING_SWITCHES: usize = 8;
pub(super) const SWITCH_HOOKS_MIN_VERSION: (u32, u32, u32) = (2, 1, 295);
// Custom model IDs default to a 1M context starting in this version.
pub(super) const MODEL_WINDOWS_MIN_VERSION: (u32, u32, u32) = (2, 1, 323);

pub(super) async fn supported(
    bin: &Path,
    cwd: &Path,
    child_env: &BTreeMap<OsString, OsString>,
    minimum: (u32, u32, u32),
) -> bool {
    let probe = async {
        // Match executable lookup in the real launch without forwarding credentials.
        let lookup_env = ["PATH", "HOME"]
            .into_iter()
            .filter_map(|key| child_env.get(OsStr::new(key)).map(|value| (key, value)));
        let (mut child, _group) = ProcessGroup::spawn(
            tokio::process::Command::new(bin)
                .arg("--version")
                .current_dir(cwd)
                .env_clear()
                .envs(lookup_env)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true),
        )
        .ok()?;
        let mut stdout = child.stdout.take()?.take(128);
        let mut output = String::new();
        stdout.read_to_string(&mut output).await.ok()?;
        drop(stdout);
        if !child.wait().await.ok()?.success() {
            return None;
        }
        let (version, name) = output.trim().split_once(' ')?;
        if name != "(Claude Code)" {
            return None;
        }
        let mut parts = version.split('.');
        let version = (
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        );
        (parts.next().is_none() && version >= minimum).then_some(())
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(2), probe).await,
        Ok(Some(()))
    )
}

pub(super) fn install(
    overlay: &mut Value,
    files: &SessionFiles,
    initial: Option<&str>,
) -> Result<()> {
    let invalid = || {
        CliError::invalid(
            "invalid_auto_compact_hooks",
            "Could not register the auto-compaction hooks",
        )
    };
    let state = files.write(STATE_FILE, b"")?;
    let executable = std::env::current_exe().map_err(|_| invalid())?;
    let quote = |path: &Path| {
        path.to_str()
            .filter(|path| !path.chars().any(char::is_control))
            .map(|path| format!("'{}'", path.replace('\'', "'\\''")))
            .ok_or_else(invalid)
    };
    let mut command = format!(
        "{} __hook auto-compact {}",
        quote(&executable)?,
        quote(&state)?
    );
    if let Some(initial) = initial {
        // The launch planner supplies a validated public model ID, not a shell expression.
        command.push_str(&format!(" {}", quote(Path::new(initial))?));
    }
    let hooks = overlay
        .as_object_mut()
        .ok_or_else(invalid)?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(invalid)?;
    for event in [
        "SessionStart",
        "PreModelSwitch",
        "PostModelSwitch",
        "PreCompact",
    ] {
        let mut rule = json!({"hooks":[{"type":"command","command":command,"timeout":2}]});
        if event == "PreCompact" {
            rule["matcher"] = json!("auto");
        }
        if event == "PreModelSwitch" {
            // Leaving a previously confirmed provider in place across a failed invalidation
            // could suppress compaction after the switch. Let Claude Code report that error.
            rule["hooks"][0]["onFailure"] = json!("block");
        }
        hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(invalid)?
            .push(rule);
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
struct Snapshot {
    session: String,
    model: Observation,
}

#[derive(Deserialize, Serialize)]
enum Observation {
    Confirmed {
        non_claude: bool,
    },
    Pending {
        latest: String,
        waiting: Vec<Switch>,
    },
    Resuming,
    Unknown,
    Ambiguous,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Switch {
    from: String,
    to: String,
}

#[derive(Deserialize)]
struct Event {
    hook_event_name: String,
    session_id: String,
    agent_id: Option<String>,
    source: Option<String>,
    model: Option<String>,
    from_model: Option<String>,
    to_model: Option<String>,
    trigger: Option<String>,
}

impl Event {
    fn switch(&self) -> Option<Switch> {
        let from = self.from_model.as_ref()?;
        let to = self.to_model.as_ref()?;
        if [from, to].iter().any(|id| !valid_label(id)) {
            return None;
        }
        Some(Switch {
            from: from.clone(),
            to: to.clone(),
        })
    }
}

fn valid_label(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn observed(model: Option<&str>) -> Observation {
    match model.and_then(|name| PublicModelId::new(name).ok()) {
        Some(model) => Observation::Confirmed {
            non_claude: matches!(model.provider(), ProviderId::OpenAi | ProviderId::Glm),
        },
        None => Observation::Unknown,
    }
}

fn read_state(file: &mut File) -> Option<Snapshot> {
    let mut bytes = Vec::new();
    file.take(MAX_STATE + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_STATE {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn write_state(mut file: File, session: String, model: Observation) -> io::Result<()> {
    let bytes = serde_json::to_vec(&Snapshot { session, model })?;
    file.rewind()?;
    file.set_len(0)?;
    file.write_all(&bytes)
}

fn open_state(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a state file"));
    }
    file.lock()?;
    Ok(file)
}

fn evaluate(event: Event, path: &Path, initial: Option<&str>) -> io::Result<bool> {
    let name = event.hook_event_name.as_str();
    if event.agent_id.is_some()
        || name == "PreCompact" && event.trigger.as_deref() != Some("auto")
        || name == "SessionStart" && event.source.as_deref() == Some("compact")
    {
        return Ok(false);
    }
    if !valid_label(&event.session_id) {
        return Err(io::Error::other("invalid session"));
    }
    if tracking_disabled(path)? {
        return Ok(false);
    }
    let mut file = match open_state(path) {
        Ok(file) => file,
        // Only the launcher can create the state file. Without it neither hook can
        // use a stale observation, so do not turn a missing file into a failed switch.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let current = read_state(&mut file)
        .filter(|snapshot| snapshot.session == event.session_id)
        .map(|snapshot| snapshot.model);
    let next = match name {
        "PreCompact" => {
            return Ok(
                matches!(current, Some(Observation::Confirmed { non_claude: true }))
                    && !tracking_disabled(path)?,
            );
        }
        "SessionStart" => match (event.source.as_deref(), event.model.as_deref()) {
            (_, Some(model)) => observed(Some(model)),
            (Some("startup"), None) => observed(initial),
            (Some("resume" | "fork"), None) => Observation::Resuming,
            _ => Observation::Unknown,
        },
        "PreModelSwitch" => {
            let mut waiting = match current {
                Some(Observation::Pending { waiting, .. }) => waiting,
                Some(Observation::Ambiguous) => return Ok(false),
                _ => Vec::new(),
            };
            if let Some(switch) = event.switch() {
                // A rejected switch has no Post. The next Pre can show that the previous
                // target was never applied, without discarding other delayed confirmations.
                if waiting.last().is_some_and(|previous| {
                    previous.from == switch.from && previous.to != switch.from
                }) {
                    waiting.pop();
                }
                if waiting.len() >= MAX_PENDING_SWITCHES {
                    Observation::Ambiguous
                } else {
                    let latest = switch.to.clone();
                    waiting.push(switch);
                    Observation::Pending { latest, waiting }
                }
            } else {
                Observation::Ambiguous
            }
        }
        "PostModelSwitch" if event.source.as_deref() == Some("resume") => {
            // A delayed resume notification is not a confirmation of an explicit switch.
            if !matches!(current, Some(Observation::Resuming)) {
                return Ok(false);
            }
            observed(event.to_model.as_deref())
        }
        "PostModelSwitch" => match current {
            Some(Observation::Pending {
                latest,
                mut waiting,
            }) => {
                // Pre hooks run in request order, Post hooks can finish in another order.
                // Do not use even the latest target until every outstanding Pre was confirmed.
                let Some(index) = event
                    .switch()
                    .and_then(|switch| waiting.iter().position(|expected| *expected == switch))
                else {
                    return write_state(file, event.session_id, Observation::Ambiguous)
                        .map(|()| false);
                };
                waiting.remove(index);
                if waiting.is_empty() {
                    observed(Some(&latest))
                } else {
                    Observation::Pending { latest, waiting }
                }
            }
            // Other Post notifications did not have a corresponding Pre. They can
            // invalidate the last observation, but cannot establish a third-party model.
            Some(Observation::Confirmed { .. }) => Observation::Unknown,
            _ => return Ok(false),
        },
        _ => return Ok(false),
    };
    write_state(file, event.session_id, next)?;
    Ok(false)
}

fn tracking_disabled(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path.with_extension("disabled")) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn disable_tracking(path: &Path) -> io::Result<()> {
    // The marker is local to this launch, and we never replace or follow an existing file.
    match File::create_new(path.with_extension("disabled")) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn run(input: impl Read, path: &Path, initial: Option<&str>) -> Response {
    let policy = || -> io::Result<bool> {
        let mut bytes = Vec::new();
        input.take(MAX_EVENT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_EVENT
            || path.file_name().and_then(|name| name.to_str()) != Some(STATE_FILE)
        {
            return Err(io::Error::other("invalid hook input"));
        }
        let event: Event = serde_json::from_slice(&bytes)?;
        let pre_switch = event.hook_event_name == "PreModelSwitch";
        match evaluate(event, path, initial) {
            Err(_) if pre_switch => disable_tracking(path).map(|()| false),
            result => result,
        }
    };
    match policy() {
        Ok(true) => Response {
            output: Output::Json(
                json!({"decision":"block","reason":"ccport: automatic compaction is disabled for the selected provider; use /compact if needed"}),
            ),
            exit: 0,
        },
        Ok(false) => Response {
            output: Output::Text(String::new()),
            exit: 0,
        },
        Err(_) => Response {
            output: Output::Text(String::new()),
            exit: 1,
        },
    }
}
