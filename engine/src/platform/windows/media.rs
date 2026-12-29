//! Media keys, headset buttons and Windows' now-playing panel, by its SystemMediaTransportControls. Windows itself decides
//! which program's keys these are when several play.

use std::sync::{Arc, mpsc};

use tokio::sync::mpsc::UnboundedSender;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs, SystemMediaTransportControls,
    SystemMediaTransportControlsButton as Button, SystemMediaTransportControlsButtonPressedEventArgs, SystemMediaTransportControlsTimelineProperties,
};
use windows::Storage::Streams::{IRandomAccessStream, RandomAccessStreamReference};
use windows::Win32::Foundation::{E_FAIL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::WinRT::{
    BSOS_DEFAULT, CreateRandomAccessStreamOverStream, ISystemMediaTransportControlsInterop, RO_INIT_MULTITHREADED, RoInitialize,
};
use windows::Win32::UI::Shell::{SHCreateMemStream, SetCurrentProcessExplicitAppUserModelID};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_POPUP,
};
use windows::core::{Error, HSTRING, Ref, Result, factory, w};

use crate::protocol::{Ask, Song, Status};

pub fn start(shared: &Arc<crate::Shared>, keys: UnboundedSender<Ask>) {
    crate::platform::panel::start(shared, move || Panel::open(keys).inspect_err(|e| log::warn!("no media keys: {e}")).ok());
}

struct Panel(SystemMediaTransportControls);

impl Panel {
    fn open(keys: UnboundedSender<Ask>) -> Result<Panel> {
        call_us_sanguine();
        // SAFETY: plain calls; the window is the engine's own and lasts as long as the engine.
        let controls: SystemMediaTransportControls = unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?.GetForWindow(unseen_window()?)?
        };
        let pressed = keys.clone();
        controls.ButtonPressed(&TypedEventHandler::new(move |_, press: Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
            // Windows makes of the key for both whichever of the two is due.
            let ask = match press.ok()?.Button()? {
                Button::Play => Ask::Resume,
                Button::Pause | Button::Stop => Ask::Pause,
                Button::Next => Ask::Next,
                Button::Previous => Ask::Previous,
                _ => return Ok(()),
            };
            let _ = pressed.send(ask);
            Ok(())
        }))?;
        controls.PlaybackPositionChangeRequested(&TypedEventHandler::new(move |_, to: Ref<PlaybackPositionChangeRequestedEventArgs>| {
            let ms = to.ok()?.RequestedPlaybackPosition()?.Duration / TICKS;
            let _ = keys.send(Ask::Seek { ms: u32::try_from(ms.max(0)).unwrap_or(u32::MAX) });
            Ok(())
        }))?;
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsStopEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        controls.SetIsPreviousEnabled(true)?;
        Ok(Panel(controls))
    }

    fn try_song(&self, song: &Song, keep_picture: bool) -> Result<()> {
        let shown = self.0.DisplayUpdater()?;
        if !keep_picture {
            shown.ClearAll()?;
        }
        shown.SetType(MediaPlaybackType::Music)?;
        let about = shown.MusicProperties()?;
        about.SetTitle(&HSTRING::from(&song.title))?;
        about.SetArtist(&HSTRING::from(&song.artist))?;
        about.SetAlbumTitle(&HSTRING::from(&song.album))?;
        shown.Update()?;
        self.0.SetIsEnabled(true)
    }

    fn try_picture(&self, file: &[u8]) -> Result<()> {
        // SAFETY: the bytes are copied before the call returns.
        let stream: IRandomAccessStream = unsafe {
            let copy = SHCreateMemStream(Some(file)).ok_or_else(|| Error::from(E_FAIL))?;
            CreateRandomAccessStreamOverStream(&copy, BSOS_DEFAULT)?
        };
        let shown = self.0.DisplayUpdater()?;
        shown.SetThumbnail(&RandomAccessStreamReference::CreateFromStream(&stream)?)?;
        shown.Update()
    }

    fn try_place(&self, status: Status, at: u32, length: u32) -> Result<()> {
        self.0.SetPlaybackStatus(match status {
            Status::Playing | Status::Loading => MediaPlaybackStatus::Playing,
            Status::Paused => MediaPlaybackStatus::Paused,
            Status::Idle => MediaPlaybackStatus::Stopped,
        })?;
        let time = |ms: u32| TimeSpan { Duration: i64::from(ms) * TICKS };
        let line = SystemMediaTransportControlsTimelineProperties::new()?;
        line.SetEndTime(time(length))?;
        line.SetMaxSeekTime(time(length))?;
        line.SetPosition(time(at))?;
        self.0.UpdateTimelineProperties(&line)
    }

    fn try_hide(&self) -> Result<()> {
        self.0.DisplayUpdater()?.ClearAll()?;
        self.0.SetIsEnabled(false)
    }
}

/// How many of Windows' units of time, ten millionths of a second, are in a millisecond.
const TICKS: i64 = 10_000;

impl crate::platform::panel::Panel for Panel {
    fn song(&mut self, song: &Song, keep_picture: bool) {
        noted(self.try_song(song, keep_picture));
    }

    fn picture(&mut self, file: &[u8]) {
        noted(self.try_picture(file));
    }

    fn place(&mut self, status: Status, at: u32, length: u32) {
        noted(self.try_place(status, at, length));
    }

    fn hide(&mut self) {
        noted(self.try_hide());
    }
}

fn noted(done: Result<()>) {
    if let Err(e) = done {
        log::warn!("the now-playing panel: {e}");
    }
}

/// The panel shows the name and icon of the Start menu entry that goes with a program. Windows knows ours by the address of the
/// window's program, as nothing else is said in it, so the engine goes by that, too.
fn call_us_sanguine() {
    let Some(window) = std::env::current_exe().ok().and_then(|engine| Some(super::window_in(engine.parent()?))) else { return };
    // SAFETY: a string that outlives the call. One that is too long is refused, and the panel then names no program.
    let named = unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(window.as_path())) };
    noted(named);
}

/// The controls belong to a window, which nobody ever sees. It has a thread of its own to answer Windows, which tells
/// every window of changes and waits for each.
fn unseen_window() -> Result<HWND> {
    extern "system" fn answer(window: HWND, what: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: what Windows sent, handed back to it as it came.
        unsafe { DefWindowProcW(window, what, w, l) }
    }
    // A window's handle is only a number, but not one that may cross threads as it is.
    let (made, window) = mpsc::channel::<Result<usize>>();
    std::thread::Builder::new()
        .name("media keys".into())
        .stack_size(128 << 10)
        .spawn(move || {
            let class = WNDCLASSW { lpfnWndProc: Some(answer), lpszClassName: w!("SanguineMediaKeys"), ..Default::default() };
            // SAFETY: plain calls with what lives longer than they take.
            unsafe {
                RegisterClassW(&class);
                let window = CreateWindowExW(WINDOW_EX_STYLE(0), class.lpszClassName, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, None, None);
                let _ = made.send(window.map(|w| w.0 as usize));
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    DispatchMessageW(&message);
                }
            }
        })
        .map_err(|_| Error::from(E_FAIL))?;
    window.recv().map_err(|_| Error::from(E_FAIL))?.map(|w| HWND(w as *mut _))
}
