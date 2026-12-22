use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use discord_rich_presence::{
    DiscordIpc, DiscordIpcClient,
    activity::{Activity, ActivityType, Timestamps},
};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use wiremann_plugin_api::{
    PlaybackSnapshot, PlaybackState, Plugin, PluginAbiInfo, PluginActivation, PluginError,
    PluginEvent, TrackMetadata, catch_plugin_panic,
    gpui::{
        App, AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, WeakEntity,
        Window,
    },
    ui::{PluginTextInput, PluginTextInputState, PluginUiContext, components},
};

const PLUGIN_ID: &str = "org.wiremann.discord-rpc";
const DEFAULT_APPLICATION_ID: &str = "1584936627028099084";
const PRESENCE_REFRESH_INTERVAL: Duration = Duration::from_secs(15);

struct DiscordRpcPlugin {
    state: Arc<PluginState>,
    runtime: Mutex<Option<PluginRuntime>>,
}

struct PluginRuntime {
    sender: SyncSender<WorkerMessage>,
    join: JoinHandle<()>,
}

enum WorkerMessage {
    InitialSnapshot(PlaybackSnapshot),
    Event(PluginEvent),
    Stop,
}

#[derive(Default)]
struct PluginState {
    config: Mutex<PluginConfig>,
    view: Mutex<Option<WeakEntity<DiscordRpcView>>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PluginConfig {
    application_id: String,
}

impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            application_id: DEFAULT_APPLICATION_ID.to_owned(),
        }
    }
}

struct ActiveTrack {
    metadata: TrackMetadata,
    position: Duration,
    observed_at_unix_seconds: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Presence {
    details: String,
    state: String,
    start: Option<i64>,
    end: Option<i64>,
}

impl Plugin for DiscordRpcPlugin {
    fn initialize(&self) -> Result<(), PluginError> {
        catch_plugin_panic("initialization", || {
            *lock(&self.state.config) = load_config()?;
            Ok(())
        })?
    }

    fn on_enable(
        &self,
        activation: PluginActivation,
        host: wiremann_plugin_api::PluginHost,
    ) -> Result<(), PluginError> {
        catch_plugin_panic("enable", || {
            let mut runtime = lock(&self.runtime);
            if runtime.is_some() {
                return Err(PluginError::new("Discord RPC worker is already running"));
            }
            let (sender, receiver) = mpsc::sync_channel(64);
            let snapshot_sender = sender.clone();
            let state = Arc::clone(&self.state);
            let join = thread::Builder::new()
                .name("discord-rpc-plugin".to_owned())
                .spawn(move || run_worker(receiver, state, activation))
                .map_err(|error| {
                    PluginError::new(format!("could not start Discord RPC worker: {error}"))
                })?;
            *runtime = Some(PluginRuntime { sender, join });
            drop(runtime);
            let playback = host.playback();
            if let Err(error) = host.spawn_background_async(
                "discord-rpc-playback-snapshot",
                move |context| async move {
                    let snapshot = match playback.snapshot().await {
                        Ok(snapshot) => snapshot,
                        Err(error) => {
                            if !context.is_cancelled() {
                                eprintln!(
                                    "[wiremann-discord-rpc] could not read initial playback state: {error}"
                                );
                            }
                            return;
                        }
                    };
                    if context.is_cancelled() {
                        return;
                    }
                    let _ = snapshot_sender.try_send(WorkerMessage::InitialSnapshot(snapshot));
                },
            ) {
                eprintln!("[wiremann-discord-rpc] could not request initial playback state: {error}");
            }
            Ok(())
        })?
    }

    fn on_disable(&self) -> Result<(), PluginError> {
        catch_plugin_panic("disable", || {
            let runtime = lock(&self.runtime).take();
            if let Some(runtime) = runtime {
                let _ = runtime.sender.try_send(WorkerMessage::Stop);
                runtime.join.join().map_err(|_| {
                    PluginError::new("Discord RPC worker panicked while stopping")
                })?;
            }
            Ok(())
        })?
    }

    fn on_event(&self, event: PluginEvent) -> Result<(), PluginError> {
        catch_plugin_panic("event callback", || {
            let runtime = lock(&self.runtime);
            let Some(runtime) = runtime.as_ref() else {
                return Ok(());
            };
            runtime
                .sender
                .try_send(WorkerMessage::Event(event))
                .map_err(|error| match error {
                    TrySendError::Full(_) => PluginError::new("Discord RPC event queue is full"),
                    TrySendError::Disconnected(_) => {
                        PluginError::new("Discord RPC background worker stopped")
                    }
                })
        })?
    }

    fn shutdown(&self) -> Result<(), PluginError> {
        Ok(())
    }

    fn create_ui_with_context(
        &self,
        cx: &mut App,
        context: PluginUiContext,
    ) -> Result<Option<wiremann_plugin_api::gpui::AnyView>, PluginError> {
        catch_plugin_panic("view creation", || {
            let config = lock(&self.state.config).clone();
            let input = cx.new(PluginTextInputState::new);
            input.update(cx, |input, cx| {
                input.set_value(config.application_id.clone(), cx);
            });
            let view = cx.new(|_| DiscordRpcView {
                theme: context.theme,
                input,
                state: Arc::clone(&self.state),
                status: if config.application_id.is_empty() {
                    "Enter a Discord Application ID to enable Rich Presence.".to_owned()
                } else if config.application_id == DEFAULT_APPLICATION_ID {
                    "Using the Wiremann Discord application. Keep Discord open.".to_owned()
                } else {
                    "Using a custom Application ID. Keep Discord open.".to_owned()
                },
            });
            *lock(&self.state.view) = Some(view.downgrade());
            Ok(Some(view.into()))
        })?
    }

    fn on_ui_context_changed(
        &self,
        cx: &mut App,
        context: PluginUiContext,
    ) -> Result<(), PluginError> {
        catch_plugin_panic("UI context update", || {
            if let Some(view) = lock(&self.state.view).clone()
                && view
                    .update(cx, |view, cx| {
                        view.theme = context.theme;
                        cx.notify();
                    })
                    .is_err()
            {
                *lock(&self.state.view) = None;
            }
        })
    }
}

struct DiscordRpcView {
    theme: wiremann_plugin_api::ui::PluginTheme,
    input: Entity<PluginTextInputState>,
    state: Arc<PluginState>,
    status: String,
}

impl Render for DiscordRpcView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let entity = cx.entity();
        let input = self.input.clone();
        let state = Arc::clone(&self.state);
        let save_entity = entity.clone();
        let save_input = input.clone();
        let save_state = Arc::clone(&state);
        let clear_entity = entity;
        let clear_input = input;

        components::column()
            .p_4()
            .gap_3()
            .child(components::label("Discord Rich Presence", &theme))
            .child(components::muted_label(
                "Share your current Wiremann track through Discord's desktop IPC.",
                &theme,
            ))
            .child(components::muted_label(
                "Uses Wiremann's Discord application by default. Enter another Application ID only to override it.",
                &theme,
            ))
            .child(
                PluginTextInput::new(&self.input, "discord-rpc-application-id", theme)
                    .placeholder("Discord Application ID"),
            )
            .child(components::row().child(components::button(
                "save-discord-rpc-settings",
                "Save Application ID",
                &theme,
                move |_, _, cx| {
                    let application_id = save_input.read(cx).value().trim().to_owned();
                    persist_from_ui(
                        Arc::clone(&save_state),
                        save_input.clone(),
                        save_entity.clone(),
                        application_id,
                        cx,
                    );
                },
            )))
            .child(components::button(
                "clear-discord-rpc-settings",
                "Use Wiremann default",
                &theme,
                move |_, _, cx| {
                    persist_from_ui(
                        Arc::clone(&state),
                        clear_input.clone(),
                        clear_entity.clone(),
                        DEFAULT_APPLICATION_ID.to_owned(),
                        cx,
                    );
                },
            ))
            .child(components::muted_label(self.status.clone(), &theme))
    }
}

fn persist_from_ui(
    state: Arc<PluginState>,
    input: Entity<PluginTextInputState>,
    entity: Entity<DiscordRpcView>,
    application_id: String,
    cx: &mut App,
) {
    if let Err(error) = validate_application_id(&application_id) {
        entity.update(cx, |view, cx| {
            view.status = error;
            cx.notify();
        });
        return;
    }

    entity.update(cx, |view, cx| {
        view.status = "Saving Discord Application ID...".to_owned();
        cx.notify();
    });

    let (sender, receiver) = async_channel::bounded(1);
    let worker_state = Arc::clone(&state);
    let saved_id = application_id.clone();
    match std::thread::Builder::new()
        .name("discord-rpc-settings".to_owned())
        .spawn(move || {
            let result = save_config(&worker_state, saved_id);
            let _ = sender.send_blocking(result);
        }) {
        Ok(_) => {
            let view = entity.downgrade();
            cx.spawn(async move |cx| {
                if let Ok(result) = receiver.recv().await {
                    let _ = view.update(cx, |view, cx| {
                        match result {
                            Ok(true) => {
                                input.update(cx, |input, cx| {
                                    input.set_value(application_id, cx);
                                });
                                view.status = if view.input.read(cx).value()
                                    == DEFAULT_APPLICATION_ID
                                {
                                    "Using the Wiremann Discord application. Keep Discord open."
                                        .to_owned()
                                } else {
                                    "Custom Application ID saved. Keep Discord open.".to_owned()
                                };
                            }
                            Ok(false) => {
                                input.update(cx, |input, cx| {
                                    input.set_value(DEFAULT_APPLICATION_ID, cx);
                                });
                                view.status =
                                    "Using the Wiremann Discord application. Keep Discord open."
                                        .to_owned();
                            }
                            Err(error) => {
                                view.status = format!("Could not save settings: {error}");
                            }
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        Err(error) => {
            entity.update(cx, |view, cx| {
                view.status = format!("Could not start settings operation: {error}");
                cx.notify();
            });
        }
    }
}

fn load_config() -> Result<PluginConfig, PluginError> {
    let path = config_path()?;
    let data = match fs::read(&path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PluginConfig::default());
        }
        Err(error) => {
            return Err(PluginError::new(format!(
                "could not read Discord RPC settings: {error}"
            )));
        }
    };
    let config: PluginConfig = serde_json::from_slice(&data).map_err(|error| {
        PluginError::new(format!("could not parse Discord RPC settings: {error}"))
    })?;
    validate_application_id(&config.application_id).map_err(PluginError::new)?;
    Ok(config)
}

fn save_config(state: &PluginState, application_id: String) -> Result<bool, String> {
    let path = config_path().map_err(|error| error.message)?;
    let is_custom = !application_id.is_empty() && application_id != DEFAULT_APPLICATION_ID;
    if is_custom {
        let parent = path
            .parent()
            .ok_or_else(|| "could not determine the plugin settings directory".to_owned())?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create plugin settings directory: {error}"))?;
        let config = PluginConfig { application_id };
        let data = serde_json::to_vec_pretty(&config)
            .map_err(|error| format!("could not encode plugin settings: {error}"))?;
        fs::write(&path, data)
            .map_err(|error| format!("could not write plugin settings: {error}"))?;
        *lock(&state.config) = config;
    } else {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("could not remove plugin settings: {error}"));
            }
        }
        *lock(&state.config) = PluginConfig::default();
    }
    Ok(is_custom)
}

fn config_path() -> Result<PathBuf, PluginError> {
    let project = ProjectDirs::from("app", "wiremann", "wiremann")
        .ok_or_else(|| PluginError::new("could not determine the Wiremann config directory"))?;
    Ok(project
        .config_dir()
        .join("plugins")
        .join(PLUGIN_ID)
        .join("settings.json"))
}

fn validate_application_id(application_id: &str) -> Result<(), String> {
    if application_id.is_empty()
        || ((17..=20).contains(&application_id.len())
            && application_id.bytes().all(|byte| byte.is_ascii_digit()))
    {
        Ok(())
    } else {
        Err("Application ID must be 17–20 digits.".to_owned())
    }
}

fn run_worker(
    receiver: Receiver<WorkerMessage>,
    state: Arc<PluginState>,
    activation: PluginActivation,
) {
    let mut active_track: Option<ActiveTrack> = None;
    let mut playback_state = PlaybackState::Stopped;
    let mut client: Option<DiscordIpcClient> = None;
    let mut connected_application_id = String::new();
    let mut last_presence: Option<Presence> = None;
    let mut last_update_at: Option<Instant> = None;
    let mut retry_at = Instant::now();
    let mut saw_playback_event = false;

    loop {
        if activation.is_cancelled() {
            break;
        }

        match receiver.recv_timeout(Duration::from_secs(1)) {
            Ok(WorkerMessage::Stop) => break,
            Ok(WorkerMessage::InitialSnapshot(snapshot)) => {
                if !saw_playback_event {
                    playback_state = snapshot.state;
                    active_track = if snapshot.state == PlaybackState::Stopped {
                        None
                    } else {
                        snapshot.current_track.map(|metadata| ActiveTrack {
                            metadata,
                            position: snapshot.position,
                            observed_at_unix_seconds: unix_timestamp(),
                        })
                    };
                }
            }
            Ok(WorkerMessage::Event(event)) => {
                saw_playback_event = true;
                match event {
                    PluginEvent::TrackChanged { track } => {
                        active_track = Some(ActiveTrack {
                            metadata: track,
                            position: Duration::ZERO,
                            observed_at_unix_seconds: unix_timestamp(),
                        });
                    }
                    PluginEvent::PlaybackStateChanged { state } => {
                        playback_state = state;
                        match state {
                            PlaybackState::Playing => {
                                if let Some(active) = active_track.as_mut() {
                                    active.observed_at_unix_seconds = unix_timestamp();
                                }
                            }
                            PlaybackState::Stopped => active_track = None,
                            PlaybackState::Paused => {}
                        }
                    }
                    PluginEvent::PlaybackProgress {
                        track,
                        position,
                        observed_at_unix_seconds,
                    } => {
                        let is_new_track = active_track
                            .as_ref()
                            .is_none_or(|active| active.metadata.key != track.key);
                        if is_new_track {
                            active_track = Some(ActiveTrack {
                                metadata: track.clone(),
                                position,
                                observed_at_unix_seconds,
                            });
                        } else if let Some(active) = active_track.as_mut() {
                            active.metadata = track;
                            active.position = position;
                            active.observed_at_unix_seconds = observed_at_unix_seconds;
                        }
                    }
                    _ => {}
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }

        let application_id = lock(&state.config).application_id.clone();
        if application_id != connected_application_id {
            disconnect(&mut client, &mut last_presence);
            connected_application_id.clone_from(&application_id);
            retry_at = Instant::now();
        }

        if active_track.is_none()
            || playback_state == PlaybackState::Stopped
            || application_id.is_empty()
        {
            clear_presence(&mut client, &mut last_presence);
            continue;
        }
        let Some(active) = active_track.as_ref() else {
            continue;
        };

        if client.is_none() && Instant::now() >= retry_at {
            let mut candidate = DiscordIpcClient::new(application_id.as_str());
            match candidate.connect() {
                Ok(()) => {
                    client = Some(candidate);
                    last_presence = None;
                }
                Err(error) => {
                    eprintln!("[wiremann-discord-rpc] Discord connection failed: {error}");
                    retry_at = Instant::now() + Duration::from_secs(5);
                    continue;
                }
            }
        }

        let presence = make_presence(active, playback_state);
        if last_presence.as_ref() == Some(&presence)
            && last_update_at
                .is_some_and(|updated| updated.elapsed() < PRESENCE_REFRESH_INTERVAL)
        {
            continue;
        }
        let update = client
            .as_mut()
            .map(|discord_client| set_presence(discord_client, &presence));
        match update {
            Some(Ok(())) => {
                last_presence = Some(presence);
                last_update_at = Some(Instant::now());
            }
            Some(Err(error)) => {
                eprintln!("[wiremann-discord-rpc] could not update presence: {error}");
                disconnect(&mut client, &mut last_presence);
                last_update_at = None;
                retry_at = Instant::now() + Duration::from_secs(5);
            }
            None => continue,
        }
    }

    disconnect(&mut client, &mut last_presence);
}

fn make_presence(active: &ActiveTrack, playback_state: PlaybackState) -> Presence {
    let details = discord_text(&active.metadata.title, "Unknown track", 128);
    let artists = if active.metadata.artists.is_empty() {
        "Unknown artist".to_owned()
    } else {
        active.metadata.artists.join(", ")
    };
    let mut state = match active.metadata.album.as_deref() {
        Some(album) if !album.trim().is_empty() => format!("{artists} - {album}"),
        _ => artists,
    };

    let (start, end) = if playback_state == PlaybackState::Playing {
        let start = active
            .observed_at_unix_seconds
            .saturating_sub(active.position.as_secs());
        let start = i64::try_from(start).unwrap_or(i64::MAX);
        let duration = i64::try_from(active.metadata.duration.as_secs()).unwrap_or(i64::MAX);
        (Some(start), Some(start.saturating_add(duration)))
    } else {
        state.push_str(" (Paused)");
        (None, None)
    };

    Presence {
        details,
        state: discord_text(&state, "Unknown artist", 128),
        start,
        end,
    }
}

fn discord_text(value: &str, fallback: &str, max_chars: usize) -> String {
    let value = value.trim();
    let value = if value.is_empty() { fallback } else { value };
    let mut chars = value.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        truncated.chars().take(max_chars.saturating_sub(3)).collect::<String>() + "..."
    } else {
        truncated
    }
}

fn set_presence(client: &mut DiscordIpcClient, presence: &Presence) -> Result<(), String> {
    let mut activity = Activity::new()
        .activity_type(ActivityType::Listening)
        .details(presence.details.as_str())
        .state(presence.state.as_str());
    if let (Some(start), Some(end)) = (presence.start, presence.end) {
        activity = activity.timestamps(Timestamps::new().start(start).end(end));
    }
    client
        .set_activity(activity)
        .map_err(|error| error.to_string())
}

fn clear_presence(
    client: &mut Option<DiscordIpcClient>,
    last_presence: &mut Option<Presence>,
) {
    if last_presence.take().is_none() {
        return;
    }
    let result = match client.as_mut() {
        Some(client) => client.clear_activity(),
        None => return,
    };
    if let Err(error) = result {
        eprintln!("[wiremann-discord-rpc] could not clear presence: {error}");
        disconnect(client, last_presence);
    }
}

fn disconnect(client: &mut Option<DiscordIpcClient>, last_presence: &mut Option<Presence>) {
    if let Some(mut client) = client.take() {
        if last_presence.take().is_some()
            && let Err(error) = client.clear_activity()
        {
            eprintln!("[wiremann-discord-rpc] could not clear presence: {error}");
        }
        if let Err(error) = client.close() {
            eprintln!("[wiremann-discord-rpc] could not close Discord connection: {error}");
        }
    }
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[unsafe(no_mangle)]
pub extern "C" fn wiremann_plugin_abi() -> PluginAbiInfo {
    PluginAbiInfo::current()
}

#[unsafe(no_mangle)]
#[allow(improper_ctypes_definitions)]
pub extern "C" fn wiremann_plugin_create() -> Option<&'static dyn Plugin> {
    catch_plugin_panic("plugin construction", || {
        Box::leak(Box::new(DiscordRpcPlugin {
            state: Arc::new(PluginState::default()),
            runtime: Mutex::new(None),
        })) as &'static dyn Plugin
    })
    .ok()
}
