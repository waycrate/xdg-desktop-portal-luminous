use std::collections::HashMap;
use std::thread::ScopedJoinHandle;

use libwayshot::{OutputInfo, TopLevel};
use stream_message::SERVER_SOCK;
use zbus::interface;

use zbus::{
    ObjectPath, OwnedVariant, Type, Variant,
    as_variant::{self, optional},
};

use serde::{Deserialize, Serialize};

use futures::{
    SinkExt, StreamExt,
    channel::mpsc::{Receiver, Sender},
};

use crate::pipewirethread::CastTarget;
use crate::utils::get_selection_from_socket;
use std::sync::Arc;
use std::sync::LazyLock;
use tokio::sync::Mutex;

use crate::PortalResponse;
use crate::pipewirethread::ScreencastThread;
use crate::request::RequestInterface;
use crate::session::{
    CursorMode, PersistMode, SESSIONS, Session, SessionType, SourceType, append_session,
};

use crate::dialog::{CopySelect, Message, TopLevelInfo, WlOutputInfo};

//use libwaysip::{SelectionType, WaySip};

#[derive(Type, Debug, Default, Serialize, Deserialize)]
/// Specified options for a [`Screencast::create_session`] request.
#[zvariant(signature = "dict")]
struct SessionCreateResult {
    #[serde(with = "as_variant")]
    session_id: String,
}

#[derive(Type, Debug, Default, Serialize, Deserialize)]
/// Specified options for a [`Screencast::select_sources`] request.
#[zvariant(signature = "dict")]
pub struct SelectSourcesOptions {
    /// A string that will be used as the last element of the handle.
    /// What types of content to record.    
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub types: Option<SourceType>,
    /// Whether to allow selecting multiple sources.
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub multiple: Option<bool>,
    /// Determines how the cursor will be drawn in the screen cast stream.
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub cursor_mode: Option<CursorMode>,
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub restore_token: Option<String>,
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub persist_mode: Option<PersistMode>,
}

#[derive(Clone, Serialize, Deserialize, Type, Default, Debug)]
/// A PipeWire stream.
pub struct Stream(pub u32, pub StreamProperties);

#[derive(Clone, Default, Type, Debug, Serialize, Deserialize)]
/// The stream properties.
#[zvariant(signature = "dict")]
pub struct StreamProperties {
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub id: Option<String>,
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub position: Option<(i32, i32)>,
    #[serde(with = "as_variant")]
    pub size: (i32, i32),
    #[serde(with = "as_variant")]
    pub source_type: SourceType,
    #[serde(with = "as_variant")]
    pub pipewire_serial: i64,
    #[serde(with = "as_variant")]
    pub mapping_id: String,
}

// TODO: this is copy from ashpd, but the dict is a little different from xdg_desktop_portal
#[derive(Clone, Default, Debug, Type, Serialize, Deserialize)]
#[zvariant(signature = "dict")]
struct StartReturnValue {
    #[serde(with = "as_variant")]
    streams: Vec<Stream>,
    #[serde(with = "as_variant")]
    persist_mode: u32,
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    restore_token: Option<String>,
}

pub struct CastSessionData {
    session_handle: String,
    cast_thread: ScreencastThread,
    streams: Vec<Stream>,
}
pub static CAST_SESSIONS: LazyLock<Arc<Mutex<Vec<CastSessionData>>>> =
    LazyLock::new(|| Arc::new(Mutex::new(Vec::new())));

pub async fn append_cast_session(session: CastSessionData) {
    let mut sessions = CAST_SESSIONS.lock().await;
    sessions.push(session)
}

pub async fn remove_cast_session(path: &str) {
    let mut sessions = CAST_SESSIONS.lock().await;
    let Some(index) = sessions
        .iter()
        .position(|the_session| the_session.session_handle == path)
    else {
        return;
    };
    sessions[index].cast_thread.stop();
    tracing::info!("session {} is stopped", sessions[index].session_handle);
    sessions.remove(index);
}

pub struct ScreenCastBackend {
    pub toplevel_capture_support: bool,
    pub sender: Sender<Message>,
    pub receiver: Receiver<CopySelect>,
}

#[interface(name = "org.freedesktop.impl.portal.ScreenCast")]
impl ScreenCastBackend {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        6
    }

    #[zbus(property)]
    fn available_cursor_modes(&self) -> u32 {
        (CursorMode::Hidden | CursorMode::Embedded | CursorMode::Metadata).bits()
    }

    #[zbus(property)]
    fn available_source_types(&self) -> u32 {
        if self.toplevel_capture_support {
            (SourceType::Monitor | SourceType::Window).bits()
        } else {
            SourceType::Monitor.bits()
        }
    }

    async fn create_session(
        &self,
        request_handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        app_id: String,
        _options: HashMap<String, Variant<'_>>,
        #[zbus(object_server)] server: &zbus::ObjectServer,
    ) -> zbus::fdo::Result<PortalResponse<SessionCreateResult>> {
        tracing::info!(
            "Start casting: path :{}, appid: {}",
            request_handle.as_str(),
            app_id
        );
        server
            .at(
                request_handle.clone(),
                RequestInterface {
                    handle_path: request_handle.clone().into(),
                    close_action: None,
                },
            )
            .await?;
        let current_session = Session::new(session_handle.clone(), SessionType::ScreenCast);
        append_session(current_session.clone()).await;
        server.at(session_handle.clone(), current_session).await?;
        Ok(PortalResponse::Success(SessionCreateResult {
            session_id: session_handle.to_string(),
        }))
    }

    async fn select_sources(
        &self,
        _request_handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: String,
        options: SelectSourcesOptions,
    ) -> zbus::fdo::Result<PortalResponse<HashMap<String, OwnedVariant>>> {
        let mut locked_sessions = SESSIONS.lock().await;
        let Some(index) = locked_sessions
            .iter()
            .position(|this_session| this_session.handle_path == session_handle.clone().into())
        else {
            tracing::warn!("No session is created or it is removed");
            return Ok(PortalResponse::Other);
        };
        locked_sessions[index].set_screencast_options(options);
        Ok(PortalResponse::Success(HashMap::new()))
    }

    async fn start(
        &mut self,
        _request_handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        _options: HashMap<String, Variant<'_>>,
    ) -> zbus::fdo::Result<PortalResponse<StartReturnValue>> {
        let cast_sessions = CAST_SESSIONS.lock().await;
        if let Some(session) = cast_sessions
            .iter()
            .find(|session| session.session_handle == session_handle.to_string())
        {
            return Ok(PortalResponse::Success(StartReturnValue {
                streams: session.streams.clone(),
                ..Default::default()
            }));
        }
        drop(cast_sessions);

        let locked_sessions = SESSIONS.lock().await;
        let Some(index) = locked_sessions
            .iter()
            .position(|this_session| this_session.handle_path == session_handle.clone().into())
        else {
            tracing::warn!("No session is created or it is removed");
            return Ok(PortalResponse::Other);
        };

        let current_session = locked_sessions[index].clone();
        if current_session.session_type != SessionType::ScreenCast {
            return Ok(PortalResponse::Other);
        }
        drop(locked_sessions);

        let show_cursor = current_session.cursor_mode.show_cursor();
        let connection = libwayshot::WayshotConnection::new().unwrap();

        use iced::widget::image;
        let top_levels = connection.get_all_toplevels();
        let mut top_levels_iced = vec![];
        use std::sync::mpsc;
        // NOTE: seems that when we shot the screen first time, it will influence the status later
        if self.toplevel_capture_support {
            top_levels_iced = {
                let tasks: Vec<(TopLevel, mpsc::Receiver<Option<image::Handle>>)> = top_levels
                    .iter()
                    .map(|top_level| {
                        let way_conn = connection.try_clone();
                        let (sender, receiver) = mpsc::channel();

                        let top_level2 = top_level.clone();
                        std::thread::spawn(move || {
                            let Ok(way_conn) = way_conn else {
                                return;
                            };

                            let image = way_conn
                                .screenshot_toplevel(top_level2, show_cursor)
                                .map(|data| {
                                    let rgba_data = data.to_rgba8();
                                    image::Handle::from_rgba(
                                        rgba_data.width(),
                                        rgba_data.height(),
                                        rgba_data.into_raw(),
                                    )
                                })
                                .ok();
                            let _ = sender.send(image);
                        });
                        (top_level.clone(), receiver)
                    })
                    .collect();
                tasks
                    .into_iter()
                    .map(|(top_level, receiver)| TopLevelInfo {
                        top_level,
                        image: receiver
                            .recv_timeout(std::time::Duration::from_millis(500))
                            .unwrap_or(None),
                    })
                    .collect()
            };
        }
        let outputs = connection.get_all_outputs();

        let (target, source_type, position, size) = if SERVER_SOCK.exists() {
            let monitors: Vec<String> = outputs.iter().map(|output| output.name.clone()).collect();
            let index = get_selection_from_socket(monitors)?;
            let position = outputs[index as usize].logical_position();
            let size = outputs[index as usize].physical_size();
            (
                CastTarget::Screen(outputs[index as usize].wl_output.clone()),
                SourceType::Monitor,
                Some((position.x, position.y)),
                (size.width as i32, size.height as i32),
            )
        } else {
            let outputs_iced: Vec<WlOutputInfo> = std::thread::scope(|scope| {
                let tasks: Vec<(OutputInfo, ScopedJoinHandle<Option<image::Handle>>)> = outputs
                    .iter()
                    .map(|output| {
                        let way_conn = connection.try_clone();
                        (
                            output.clone(),
                            scope.spawn(move || {
                                let Ok(way_conn) = way_conn else {
                                    return None;
                                };

                                way_conn
                                    .screenshot_single_output(output, show_cursor)
                                    .map(|data| {
                                        let rgba_data = data.to_rgba8();
                                        image::Handle::from_rgba(
                                            rgba_data.width(),
                                            rgba_data.height(),
                                            rgba_data.into_raw(),
                                        )
                                    })
                                    .ok()
                            }),
                        )
                    })
                    .collect();
                tasks
                    .into_iter()
                    .map(|(output, task)| WlOutputInfo {
                        output,
                        image: task.join().unwrap_or(None),
                    })
                    .collect()
            });

            let _ = self
                .sender
                .send(Message::ScreenCastOpen {
                    top_levels: top_levels_iced,
                    screens: outputs_iced,
                    show_cursor,
                })
                .await;
            let Some(select) = self.receiver.next().await else {
                return Ok(PortalResponse::Cancelled);
            };
            match select {
                CopySelect::Screen { index, .. } => {
                    let position = outputs[index].logical_position();
                    let size = outputs[index].logical_size();
                    (
                        CastTarget::Screen(outputs[index].wl_output.clone()),
                        SourceType::Monitor,
                        Some((position.x, position.y)),
                        (size.width as i32, size.height as i32),
                    )
                }
                CopySelect::Window { index, .. } => (
                    CastTarget::TopLevel(top_levels[index].handle.clone()),
                    SourceType::Window,
                    None,
                    (0, 0),
                ),
                _ => {
                    return Ok(PortalResponse::Cancelled);
                }
            }
        };

        let cast_thread = ScreencastThread::start_cast(show_cursor, target, connection)
            .await
            .map_err(|e| {
                zbus::Error::Failure(format!("cannot start pipewire stream, error: {e}"))
            })?;

        let node_id = cast_thread.node_id();
        let pipewire_serial = cast_thread.object_serial();
        let streams = vec![Stream(
            node_id,
            StreamProperties {
                source_type,
                position,
                size,
                pipewire_serial,
                ..Default::default()
            },
        )];
        append_cast_session(CastSessionData {
            session_handle: session_handle.to_string(),
            cast_thread,
            streams: streams.clone(),
        })
        .await;

        Ok(PortalResponse::Success(StartReturnValue {
            streams,
            ..Default::default()
        }))
    }
}
