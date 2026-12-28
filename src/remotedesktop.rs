mod dispatch;
mod remote_thread;
mod state;

use libwayshot::WayshotConnection;
use libwaysip::{SelectionType, WaySip};
pub use remote_thread::RemoteControl;
use stream_message::SERVER_SOCK;
use wayland_client::protocol::wl_output;

use std::collections::HashMap;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, LazyLock};

use reis::eis;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use zbus::{
    Fd, ObjectPath, OwnedObjectPath, OwnedVariant, Type, Variant,
    as_variant::{self, optional},
};
use zbus::{interface, object_server::ResponseDispatchNotifier};

use crate::PortalResponse;
use crate::backend::get_wlconnection;
use crate::dialog::{CopySelect, Message, PermissionMode, PermissionResult};
use crate::pipewirethread::CastTarget;
use crate::pipewirethread::ScreencastThread;
use crate::request::RequestInterface;
use crate::session::{
    DeviceType, PersistMode, SESSIONS, Session, SessionType, SourceType, append_session,
};
use crate::settings::WHITE_LIST_MAINTAINER;
use crate::utils::get_selection_from_socket;

use crate::eis_server::{EIS_SERVER, EisRegion, EisServerMsg};

use crate::utils::{InputEvent, InputRequest};

use crate::settings::SETTING_CONFIG;

use futures::{
    SinkExt, StreamExt,
    channel::mpsc::{Receiver as FutReceiver, Sender as FutSender},
};

#[derive(Type, Debug, Default, Serialize, Deserialize)]
/// Specified options for a [`Screencast::create_session`] request.
#[zvariant(signature = "dict")]
struct SessionCreateResult {
    #[serde(with = "as_variant")]
    handle_token: String,
}

#[derive(Clone, Serialize, Deserialize, Type, Default, Debug)]
/// A PipeWire stream.
pub struct Stream(u32, StreamProperties);

#[derive(Clone, Default, Type, Debug, Serialize, Deserialize)]
/// The stream properties.
#[zvariant(signature = "dict")]
struct StreamProperties {
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    id: Option<String>,
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    position: Option<(i32, i32)>,
    #[serde(with = "as_variant")]
    size: (i32, i32),
    #[serde(with = "as_variant")]
    source_type: SourceType,
}

// TODO: this is copy from ashpd, but the dict is a little different from xdg_desktop_portal
#[derive(Clone, Default, Debug, Type, Serialize, Deserialize)]
#[zvariant(signature = "dict")]
struct RemoteStartReturnValue {
    #[serde(with = "as_variant")]
    streams: Vec<Stream>,
    #[serde(with = "as_variant")]
    devices: DeviceType,
    #[serde(with = "as_variant")]
    clipboard_enabled: bool,
    #[serde(with = "as_variant")]
    screen_share_enabled: bool,
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    restore_data: Option<RestoreData>,
}

fn remote_start_response(
    session_handle: &ObjectPath<'_>,
    value: RemoteStartReturnValue,
) -> ResponseDispatchNotifier<PortalResponse<RemoteStartReturnValue>> {
    let clipboard_enabled = value.clipboard_enabled;
    let (response, listener) = ResponseDispatchNotifier::new(PortalResponse::Success(value));
    if clipboard_enabled {
        let key: OwnedObjectPath = session_handle.to_owned().into();
        tokio::spawn(async move {
            listener.await; // resolves once the Start reply is on the bus
            crate::clipboard::spawn_clipboard_forwarder(&key).await;
        });
    }
    response
}

fn remote_start_other() -> ResponseDispatchNotifier<PortalResponse<RemoteStartReturnValue>> {
    ResponseDispatchNotifier::new(PortalResponse::Other).0
}

#[derive(Type, Debug, Default, Deserialize, Serialize, Clone)]
#[zvariant(signature = "(suv)")]
pub struct RestoreData {
    pub vendor_name: String,
    pub version: u32,
    #[serde(with = "as_variant")]
    pub data: LuminousData,
}

pub const VENDOR_NAME: &str = "luminous";
pub const RESTORE_DATA_VERSION: u32 = 1;

impl RestoreData {
    pub fn new(data: LuminousData) -> Self {
        Self {
            vendor_name: VENDOR_NAME.to_owned(),
            version: RESTORE_DATA_VERSION,
            data,
        }
    }
}

#[derive(Type, Debug, Default, Deserialize, Serialize, Clone)]
pub struct LuminousData {
    pub display: String,
}

#[derive(Type, Debug, Default, Deserialize, Serialize)]
/// Specified options for a [`RemoteDesktop::select_devices`] request.
#[zvariant(signature = "dict")]
pub struct SelectDevicesOptions {
    /// A string that will be used as the last element of the handle.
    /// The device types to request remote controlling of. Default is all.
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub types: Option<DeviceType>,
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub restore_data: Option<RestoreData>,
    #[serde(with = "optional", skip_serializing_if = "Option::is_none", default)]
    pub persist_mode: Option<PersistMode>,
}

pub struct RemoteSessionData {
    pub session_handle: String,
    pub cast_thread: Option<ScreencastThread>,
    pub remote_control: RemoteControl,
    pub restore_data: Option<RestoreData>,
}

impl RemoteSessionData {
    pub fn new(
        session_handle: String,
        cast_thread: Option<ScreencastThread>,
        remote_control: RemoteControl,
        restore_data: impl Into<Option<RestoreData>>,
    ) -> Self {
        Self {
            session_handle,
            cast_thread,
            remote_control,
            restore_data: restore_data.into(),
        }
    }
}

impl RemoteSessionData {
    fn stop(&self) {
        self.remote_control.stop();
        if let Some(cast_thread) = &self.cast_thread {
            cast_thread.stop();
        }
        EIS_SERVER
            .0
            .send(EisServerMsg::RemoveListener(self.session_handle.clone()))
            .unwrap();
    }

    fn streams(&self) -> Vec<Stream> {
        let Some(cast_thread) = &self.cast_thread else {
            return vec![];
        };
        vec![Stream(cast_thread.node_id(), StreamProperties::default())]
    }
}

pub static REMOTE_SESSIONS: LazyLock<Arc<Mutex<Vec<RemoteSessionData>>>> =
    LazyLock::new(|| Arc::new(Mutex::new(Vec::new())));

pub async fn append_remote_session(session: RemoteSessionData) {
    let mut sessions = REMOTE_SESSIONS.lock().await;
    sessions.push(session)
}

pub async fn remove_remote_session(session_handle: ObjectPath<'_>) {
    let mut sessions = REMOTE_SESSIONS.lock().await;
    let Some(index) = sessions
        .iter()
        .position(|the_session| the_session.session_handle == session_handle.as_str())
    else {
        return;
    };
    sessions[index].stop();
    tracing::info!("session {} is stopped", sessions[index].session_handle);
    sessions.remove(index);
}

async fn notify_input_event(
    session_handle: ObjectPath<'_>,
    event: InputRequest,
) -> zbus::fdo::Result<()> {
    let mut remote_sessions = REMOTE_SESSIONS.lock().await;
    let Some(session) = remote_sessions
        .iter_mut()
        .find(|session| session.session_handle == session_handle.to_string())
    else {
        return Ok(());
    };
    let remote_control = &session.remote_control;
    remote_control
        .sender
        .send(event)
        .map_err(|_| zbus::Error::Failure("Send failed".to_string()))?;
    Ok(())
}

fn option_bool(options: &HashMap<String, Variant<'_>>, key: &str) -> bool {
    options
        .get(key)
        .and_then(|value| value.downcast_ref::<bool>().ok())
        .unwrap_or(false)
}

pub async fn handle_input_event(
    InputEvent {
        session_handle,
        request,
    }: InputEvent,
) {
    if let Ok(path) = ObjectPath::try_from(session_handle) {
        let _ = notify_input_event(path, request).await;
    }
}

#[derive(Debug)]
pub struct RemoteDesktopBackend {
    last_file: Option<UnixStream>,
    sender: FutSender<Message>,
    receiver: FutReceiver<CopySelect>,
    region: EisRegion,
}

impl RemoteDesktopBackend {
    pub fn new(sender: FutSender<Message>, receiver: FutReceiver<CopySelect>) -> Self {
        Self {
            last_file: None,
            sender,
            receiver,
            region: EisRegion::default(),
        }
    }
}

// One call at a time, in order: with a task per call, a press and its release sent back to back
// could swap, leaving the button or key held
#[interface(name = "org.freedesktop.impl.portal.RemoteDesktop", spawn = false)]
impl RemoteDesktopBackend {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }

    #[zbus(property)]
    fn available_device_types(&self) -> u32 {
        (DeviceType::Keyboard | DeviceType::Pointer | DeviceType::TouchScreen).bits()
    }

    async fn create_session(
        &mut self,
        request_handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        app_id: String,
        _options: HashMap<String, Variant<'_>>,
        #[zbus(object_server)] server: &zbus::ObjectServer,
    ) -> zbus::fdo::Result<PortalResponse<SessionCreateResult>> {
        tracing::info!(
            "Start remoting: path :{}, appid: {}",
            request_handle.as_str(),
            app_id
        );
        if SETTING_CONFIG.lock().await.remote_permission_check
            // If it is failed
            && !WHITE_LIST_MAINTAINER.check_remote(&app_id).await
        {
            self.sender
                .send(Message::PermissionDialog {
                    message: format!("Allow '{}' to make remote?", app_id),
                    mode: PermissionMode::Remote,
                    id_valid: !app_id.is_empty(),
                })
                .await
                .map_err(|e| zbus::Error::Failure(e.to_string()))?;

            match self.receiver.next().await {
                Some(CopySelect::Permission(PermissionResult::AlwaysAllow)) => {
                    WHITE_LIST_MAINTAINER.add_remote_whitelist(&app_id).await;
                }
                Some(CopySelect::Permission(PermissionResult::AllowOnce)) => {}
                _ => {
                    return Ok(PortalResponse::Cancelled);
                }
            }
            // reserve time to let dialog disappear
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        server
            .at(
                request_handle.clone(),
                RequestInterface {
                    handle_path: request_handle.clone().into(),
                    close_action: None,
                },
            )
            .await?;
        let current_session = Session::new(session_handle.clone(), SessionType::Remote);
        append_session(current_session.clone()).await;
        server.at(session_handle.clone(), current_session).await?;
        Ok(PortalResponse::Success(SessionCreateResult {
            handle_token: session_handle.to_string(),
        }))
    }

    async fn select_devices(
        &self,
        _request_handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: String,
        options: SelectDevicesOptions,
    ) -> zbus::fdo::Result<PortalResponse<HashMap<String, OwnedVariant>>> {
        let mut locked_sessions = SESSIONS.lock().await;
        let Some(index) = locked_sessions
            .iter()
            .position(|this_session| this_session.handle_path == session_handle.clone().into())
        else {
            tracing::warn!("No session is created or it is removed");
            return Ok(PortalResponse::Other);
        };
        if locked_sessions[index].session_type != SessionType::Remote {
            return Ok(PortalResponse::Other);
        }
        locked_sessions[index].set_remote_options(options);
        Ok(PortalResponse::Success(HashMap::new()))
    }

    async fn start(
        &mut self,
        _request_handle: ObjectPath<'_>,
        session_handle: ObjectPath<'_>,
        _app_id: String,
        _parent_window: String,
        _options: HashMap<String, Variant<'_>>,
        #[zbus(connection)] dbus_connection: &zbus::Connection,
    ) -> zbus::fdo::Result<ResponseDispatchNotifier<PortalResponse<RemoteStartReturnValue>>> {
        let mut locked_sessions = SESSIONS.lock().await;
        let Some(index) = locked_sessions
            .iter()
            .position(|this_session| this_session.handle_path == session_handle.clone().into())
        else {
            tracing::warn!("No session is created or it is removed");
            return Ok(remote_start_other());
        };

        let current_session = &mut locked_sessions[index];
        if current_session.session_type != SessionType::Remote {
            return Ok(remote_start_other());
        }
        let device_type = current_session.device_type;
        let clipboard_requested = current_session.clipboard_requested;

        let remote_sessions = REMOTE_SESSIONS.lock().await;
        if let Some(session) = remote_sessions
            .iter()
            .find(|session| session.session_handle == session_handle.to_string())
        {
            let restore_data = session.restore_data.clone();
            let streams = session.streams();
            drop(remote_sessions);
            let clipboard_enabled = clipboard_requested
                && crate::clipboard::ensure_clipboard_session(
                    &session_handle,
                    dbus_connection.clone(),
                )
                .await;
            return Ok(remote_start_response(
                &session_handle,
                RemoteStartReturnValue {
                    streams,
                    devices: device_type,
                    clipboard_enabled,
                    screen_share_enabled: current_session.screen_share_enabled,
                    restore_data,
                },
            ));
        }

        let screen_share_enabled = current_session.screen_share_enabled;
        let mut streams = vec![];
        let mut cast_thread = None;
        let connection =
            libwayshot::WayshotConnection::from_connection(get_wlconnection()).unwrap();
        let RemoteInfo {
            space_width,
            space_height,
            x,
            y,
            wl_output,
            output_name,
            ..
        } = if !screen_share_enabled {
            get_whole_layout_info(&connection)?
        } else if let Some(RestoreData {
            vendor_name,
            version,
            data,
        }) = current_session.restore_data.clone()
            && current_session.persist_mode.is_persist()
            && vendor_name == VENDOR_NAME
            && version == RESTORE_DATA_VERSION
            && let Some(display) = connection
                .get_all_outputs()
                .iter()
                .find(|output_info| output_info.name == data.display)
        {
            let libwayshot::Size {
                width: space_width,
                height: space_height,
            } = space_size(&connection);

            let libwayshot::region::Position { x, y } = display.logical_region.inner.position;
            // EIS / virtual-pointer coords are compositor-logical (fractional scale).
            // Match input_capture, which already uses logical_region.
            let libwayshot::region::Size { width, height } = display.logical_region.inner.size;
            RemoteInfo {
                x,
                y,
                space_width,
                space_height,
                width,
                height,
                output_name: display.name.to_owned(),
                wl_output: display.wl_output.clone(),
            }
        } else {
            get_monitor_info_from_socket(&connection)?
        };
        if screen_share_enabled {
            let show_cursor = current_session.cursor_mode.show_cursor();

            let output = wl_output;

            let cast_thread_target =
                ScreencastThread::start_cast(show_cursor, CastTarget::Screen(output), connection)
                    .await
                    .map_err(|e| {
                        zbus::Error::Failure(format!("cannot start pipewire stream, error: {e}"))
                    })?;

            let node_id = cast_thread_target.node_id();
            streams.push(Stream(
                node_id,
                StreamProperties {
                    size: (space_width, space_height),
                    source_type: SourceType::Monitor,
                    ..Default::default()
                },
            ));
            cast_thread = Some(cast_thread_target);
        }
        let remote_control =
            RemoteControl::init(x as u32, y as u32, space_width as u32, space_height as u32);
        self.region = EisRegion {
            x: x as u32,
            y: y as u32,
            width: space_width as u32,
            height: space_height as u32,
        };
        let restore_data = current_session.persist_mode.is_persist().then(|| {
            RestoreData::new(LuminousData {
                display: output_name,
            })
        });
        current_session.restore_data = restore_data.clone();
        let _ = current_session;
        drop(remote_sessions);
        append_remote_session(RemoteSessionData::new(
            session_handle.to_string(),
            cast_thread,
            remote_control,
            restore_data.clone(),
        ))
        .await;
        drop(locked_sessions);
        let clipboard_enabled = clipboard_requested
            && crate::clipboard::ensure_clipboard_session(&session_handle, dbus_connection.clone())
                .await;
        Ok(remote_start_response(
            &session_handle,
            RemoteStartReturnValue {
                streams,
                devices: device_type,
                clipboard_enabled,
                screen_share_enabled,
                restore_data,
            },
        ))
    }

    // keyboard and else
    async fn notify_pointer_motion(
        &self,
        session_handle: ObjectPath<'_>,
        _options: HashMap<String, Variant<'_>>,
        dx: f64,
        dy: f64,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(session_handle, InputRequest::PointerMotion { dx, dy }).await
    }

    async fn notify_pointer_motion_absolute(
        &self,
        session_handle: ObjectPath<'_>,
        _options: HashMap<String, Variant<'_>>,
        _steam: u32,
        x: f64,
        y: f64,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(session_handle, InputRequest::PointerMotionAbsolute { x, y }).await
    }

    async fn notify_pointer_button(
        &self,
        session_handle: ObjectPath<'_>,
        _options: HashMap<String, Variant<'_>>,
        button: i32,
        state: u32,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(
            session_handle,
            InputRequest::PointerButton { button, state },
        )
        .await
    }

    async fn notify_pointer_axis(
        &self,
        session_handle: ObjectPath<'_>,
        options: HashMap<String, Variant<'_>>,
        dx: f64,
        dy: f64,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(
            session_handle,
            InputRequest::PointerAxis {
                dx,
                dy,
                finish: option_bool(&options, "finish"),
            },
        )
        .await
    }

    async fn notify_pointer_axis_discrete(
        &self,
        session_handle: ObjectPath<'_>,
        _options: HashMap<String, Variant<'_>>,
        axis: u32,
        steps: i32,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(
            session_handle,
            InputRequest::PointerAxisDiscrete { axis, steps },
        )
        .await
    }

    async fn notify_keyboard_keycode(
        &self,
        session_handle: ObjectPath<'_>,
        _options: HashMap<String, Variant<'_>>,
        keycode: i32,
        state: u32,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(
            session_handle,
            InputRequest::KeyboardKeycode { keycode, state },
        )
        .await
    }

    async fn notify_keyboard_keysym(
        &self,
        session_handle: ObjectPath<'_>,
        _options: HashMap<String, Variant<'_>>,
        keysym: i32,
        state: u32,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(
            session_handle,
            InputRequest::KeyboardKeysym { keysym, state },
        )
        .await
    }

    async fn notify_touch_down(
        &self,
        session_handle: ObjectPath<'_>,
        _options: HashMap<String, Variant<'_>>,
        _stream: u32,
        slot: u32,
        x: f64,
        y: f64,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(session_handle, InputRequest::TouchDown { slot, x, y }).await
    }

    async fn notify_touch_motion(
        &self,
        session_handle: ObjectPath<'_>,
        _options: HashMap<String, Variant<'_>>,
        _stream: u32,
        slot: u32,
        x: f64,
        y: f64,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(session_handle, InputRequest::TouchMotion { slot, x, y }).await
    }

    async fn notify_touch_up(
        &self,
        session_handle: ObjectPath<'_>,
        _options: HashMap<String, Variant<'_>>,
        slot: u32,
    ) -> zbus::fdo::Result<()> {
        notify_input_event(session_handle, InputRequest::TouchUp { slot }).await
    }

    #[zbus(name = "ConnectToEIS")]
    fn connect_to_eis(
        &mut self,
        session_handle: ObjectPath<'_>,
        _app_id: String,
        _options: HashMap<String, Variant<'_>>,
    ) -> zbus::fdo::Result<Fd<'_>> {
        let listener = eis::Listener::bind_auto()
            .map_err(|e| zbus::Error::Failure(format!("Failed to create EIS listener: {}", e)))?;

        let path = listener.path();
        use std::os::unix::net::UnixStream;
        let stream = UnixStream::connect(path).map_err(|e| {
            zbus::Error::Failure(format!("Failed to open unix stream: {path:?} with {e}"))
        })?;
        self.last_file = Some(stream);

        EIS_SERVER
            .0
            .send(EisServerMsg::NewListener(
                listener,
                session_handle.to_string(),
                self.region,
            ))
            .unwrap();

        Ok(Fd::from(self.last_file.as_ref().unwrap().as_fd()))
    }
}

#[derive(Debug, Clone)]
pub struct RemoteInfo {
    pub x: i32,
    pub y: i32,
    pub space_width: i32,
    pub space_height: i32,
    pub width: u32,
    pub height: u32,
    pub output_name: String,
    pub wl_output: wl_output::WlOutput,
}

pub fn space_size(connection: &WayshotConnection) -> libwayshot::Size<i32> {
    let mut space_width = 0;
    let mut space_height = 0;

    let outputs = connection.get_all_outputs();
    for output in outputs {
        let libwayshot::region::Position { x, y } = output.logical_region.inner.position;
        // Match input_capture: logical size so absolute pointer coords match the compositor.
        let libwayshot::region::Size { width, height } = output.logical_region.inner.size;
        space_width = space_width.max(width as i32 + x);
        space_height = space_height.max(height as i32 + y)
    }

    libwayshot::Size {
        width: space_width,
        height: space_height,
    }
}

/// The whole output layout, for sessions that only inject input. The virtual pointer maps absolute
/// motion across the bounding box of all outputs, so the origin is 0,0 wherever that box starts.
fn get_whole_layout_info(connection: &WayshotConnection) -> zbus::fdo::Result<RemoteInfo> {
    let outputs = connection.get_all_outputs();
    let first = outputs
        .first()
        .ok_or_else(|| zbus::Error::Failure("No outputs available".to_string()))?;

    let (mut left, mut top) = (i32::MAX, i32::MAX);
    let (mut right, mut bottom) = (i32::MIN, i32::MIN);
    for output in outputs {
        let libwayshot::region::Position { x, y } = output.logical_region.inner.position;
        let libwayshot::region::Size { width, height } = output.logical_region.inner.size;
        left = left.min(x);
        top = top.min(y);
        right = right.max(x + width as i32);
        bottom = bottom.max(y + height as i32);
    }

    Ok(RemoteInfo {
        x: 0,
        y: 0,
        space_width: right - left,
        space_height: bottom - top,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
        output_name: first.name.to_owned(),
        wl_output: first.wl_output.clone(),
    })
}

pub fn get_monitor_info_from_socket(
    connection: &WayshotConnection,
) -> zbus::fdo::Result<RemoteInfo> {
    let libwayshot::Size {
        width: space_width,
        height: space_height,
    } = space_size(connection);
    let outputs = connection.get_all_outputs();
    if outputs.len() == 1 {
        let output = &outputs[0];

        let libwayshot::region::Position { x, y } = output.logical_region.inner.position;
        let libwayshot::region::Size { width, height } = output.logical_region.inner.size;
        return Ok(RemoteInfo {
            x,
            y,
            space_width,
            space_height,
            width,
            height,
            output_name: output.name.to_owned(),
            wl_output: output.wl_output.clone(),
        });
    }
    if SERVER_SOCK.exists() {
        let monitors: Vec<String> = outputs.iter().map(|output| output.name.clone()).collect();
        let index = get_selection_from_socket(monitors)?;
        let output = &outputs[index as usize];
        let libwayshot::region::Position { x, y } = output.logical_region.inner.position;
        let libwayshot::region::Size { width, height } = output.logical_region.inner.size;
        Ok(RemoteInfo {
            x,
            y,
            width,
            height,
            space_width,
            space_height,
            output_name: output.name.to_owned(),
            wl_output: output.wl_output.clone(),
        })
    } else {
        let info = match WaySip::new()
            .with_connection(connection.conn.clone())
            .with_selection_type(SelectionType::Screen)
            .get()
        {
            Ok(Some(info)) => info,
            Ok(None) => return Err(zbus::Error::Failure("You cancel it".to_string()).into()),
            Err(e) => return Err(zbus::Error::Failure(format!("wayland error, {e}")).into()),
        };

        let screen_info = info.screen_info;

        let libwaysip::Position { x, y } = screen_info.get_position();
        let libwaysip::Size { width, height } = screen_info.get_size();
        Ok(RemoteInfo {
            x,
            y,
            width: width as u32,
            height: height as u32,
            space_width,
            space_height,
            output_name: screen_info.name.to_owned(),
            wl_output: screen_info.wl_output,
        })
    }
}
