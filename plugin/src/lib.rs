use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use wiremann_plugin_api::{
    Plugin, PluginAbiInfo, PluginError, PluginEvent, catch_plugin_panic,
    gpui::{
        App, AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled, WeakEntity,
        Window,
    },
    ui::{PluginTextInput, PluginTextInputState, PluginUiContext, components},
};

const PLUGIN_ID: &str = "org.wiremann.discord-rpc";

struct DiscordRpcPlugin {
    state: Arc<PluginState>,
}

#[derive(Default)]
struct PluginState {
    config: Mutex<PluginConfig>,
    view: Mutex<Option<WeakEntity<DiscordRpcView>>>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct PluginConfig {
    application_id: String,
}

impl Plugin for DiscordRpcPlugin {
    fn initialize(&self) -> Result<(), PluginError> {
        catch_plugin_panic("initialization", || {
            *lock(&self.state.config) = load_config()?;
            Ok(())
        })?
    }

    fn on_event(&self, _event: PluginEvent) -> Result<(), PluginError> {
        Ok(())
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
                    "Create a Discord application and paste its Application ID.".to_owned()
                } else {
                    "Application ID saved. Keep the Discord desktop client open.".to_owned()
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
                "Clear Application ID",
                &theme,
                move |_, _, cx| {
                    persist_from_ui(
                        Arc::clone(&state),
                        clear_input.clone(),
                        clear_entity.clone(),
                        String::new(),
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
                                view.status =
                                    "Application ID saved. Keep the Discord desktop client open."
                                        .to_owned();
                            }
                            Ok(false) => {
                                input.update(cx, |input, cx| input.set_value("", cx));
                                view.status = "Application ID cleared.".to_owned();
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
    let configured = !application_id.is_empty();
    if configured {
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
    Ok(configured)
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
        })) as &'static dyn Plugin
    })
    .ok()
}
