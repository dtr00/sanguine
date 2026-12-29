//! Media keys, headset buttons and Now Playing in macOS's Control Center, by its MediaPlayer library. macOS itself decides
//! which program's keys these are when several play.
//!
//! The library is loaded when the first song plays, so everything in it is asked for by name. It works only on the program's
//! first thread, which is why the engine runs on another one here.

use std::cell::RefCell;
use std::ffi::{CStr, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{Encode, Encoding, class, msg_send};
use tokio::sync::mpsc::UnboundedSender;

use crate::protocol::{Ask, Song, Status};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopRun();
}

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

/// Runs the engine on a thread of its own, and leaves the program's first one to macOS. The program ends with the engine.
pub fn run(engine: fn()) {
    let ends = move || {
        let ended = std::panic::catch_unwind(engine);
        std::process::exit(if ended.is_ok() { 0 } else { 101 });
    };
    let _ = FIRST.set(std::thread::current());
    // As much room as the first thread has.
    std::thread::Builder::new().stack_size(8 << 20).spawn(ends).expect("a thread for the engine");
    loop {
        // Until there is work, and again if macOS ever has nothing more to wait for.
        std::thread::park();
        // SAFETY: a plain call.
        unsafe { CFRunLoopRun() };
    }
}

/// The program's first thread, which sleeps until it is given something to do.
static FIRST: OnceLock<Thread> = OnceLock::new();

/// Has the program's first thread do `work`, after what it was given before.
fn on_first_thread(work: impl FnOnce() + Send + 'static) {
    type Work = Box<dyn FnOnce() + Send>;
    extern "C" fn act(work: *mut c_void) {
        // SAFETY: the box made below, which comes here once.
        let work = unsafe { Box::from_raw(work.cast::<Work>()) };
        autoreleasepool(|_| work());
    }
    let work: Box<Work> = Box::new(Box::new(work));
    // SAFETY: the system's own queue, and a box that `act` takes back.
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, Box::into_raw(work).cast(), act) };
    if let Some(first) = FIRST.get() {
        first.unpark();
    }
}

pub fn start(shared: &Arc<crate::Shared>, keys: UnboundedSender<Ask>) {
    crate::platform::panel::start(shared, move || {
        on_first_thread(move || match Shown::open(keys) {
            Some(shown) => SHOWN.set(Some(shown)),
            None => log::warn!("no media keys: macOS's MediaPlayer library is not as expected"),
        });
        Some(Panel)
    });
}

thread_local! {
    /// What the panel shows. Only the first thread has one.
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

/// Passes everything on to the first thread.
struct Panel;

fn with_shown(act: impl FnOnce(&mut Shown) + Send + 'static) {
    on_first_thread(move || {
        SHOWN.with_borrow_mut(|shown| {
            if let Some(shown) = shown {
                act(shown);
            }
        })
    });
}

impl crate::platform::panel::Panel for Panel {
    fn song(&mut self, song: &Song, keep_picture: bool) {
        let song = song.clone();
        with_shown(move |shown| shown.song(&song, keep_picture));
    }

    fn picture(&mut self, file: &[u8]) {
        let file = file.to_vec();
        with_shown(move |shown| shown.picture(&file));
    }

    fn place(&mut self, status: Status, at: u32, length: u32) {
        with_shown(move |shown| shown.place(status, at, length));
    }

    fn hide(&mut self) {
        with_shown(|shown| shown.tell(None, STOPPED));
    }
}

type Object = Retained<AnyObject>;

/// `CGSize`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Size {
    width: f64,
    height: f64,
}

// SAFETY: it is laid out as the system's own is.
unsafe impl Encode for Size {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}

fn words(text: &str) -> Option<Object> {
    const UTF_8: usize = 4;
    // SAFETY: the bytes are copied, and are in the encoding that is named.
    unsafe { msg_send![msg_send![class!(NSString), alloc], initWithBytes: text.as_ptr().cast::<c_void>(), length: text.len(), encoding: UTF_8] }
}

/// `MPNowPlayingPlaybackState`.
const PLAYING: usize = 1;
const PAUSED: usize = 2;
const STOPPED: usize = 3;

struct Shown {
    center: Object,
    /// What is known of the song, under the library's own names.
    about: Object,
    names: Names,
    playing: Arc<AtomicBool>,
}

struct Names {
    title: Object,
    artist: Object,
    album: Object,
    picture: Object,
    length: Object,
    place: Object,
    speed: Object,
}

/// The library, if it is there. It is never let go of.
struct Library(NonNull<c_void>);

impl Library {
    fn load() -> Option<Library> {
        // SAFETY: a string that ends in a zero. The library is the system's own.
        NonNull::new(unsafe { libc::dlopen(c"/System/Library/Frameworks/MediaPlayer.framework/MediaPlayer".as_ptr(), libc::RTLD_LAZY) }).map(Library)
    }

    fn name(&self, name: &CStr) -> Option<Object> {
        // SAFETY: each of the names asked for is a string object that lasts as long as the library.
        unsafe {
            let at = libc::dlsym(self.0.as_ptr(), name.as_ptr()).cast::<*mut AnyObject>();
            Retained::retain(*at.as_ref()?)
        }
    }
}

impl Shown {
    fn open(keys: UnboundedSender<Ask>) -> Option<Shown> {
        let library = Library::load()?;
        let names = Names {
            title: library.name(c"MPMediaItemPropertyTitle")?,
            artist: library.name(c"MPMediaItemPropertyArtist")?,
            album: library.name(c"MPMediaItemPropertyAlbumTitle")?,
            picture: library.name(c"MPMediaItemPropertyArtwork")?,
            length: library.name(c"MPMediaItemPropertyPlaybackDuration")?,
            place: library.name(c"MPNowPlayingInfoPropertyElapsedPlaybackTime")?,
            speed: library.name(c"MPNowPlayingInfoPropertyPlaybackRate")?,
        };
        let (center, commands) = (AnyClass::get(c"MPNowPlayingInfoCenter")?, AnyClass::get(c"MPRemoteCommandCenter")?);
        // SAFETY: these classes answer to these names since macOS 10.12, on this thread.
        let (center, commands, about): (Object, Object, Object) =
            unsafe { (msg_send![center, defaultCenter], msg_send![commands, sharedCommandCenter], msg_send![class!(NSMutableDictionary), dictionary]) };
        let playing = Arc::new(AtomicBool::new(false));
        listen(&commands, &keys, &playing);
        Some(Shown { center, about, names, playing })
    }

    fn put(&self, name: &AnyObject, value: &AnyObject) {
        // SAFETY: a dictionary that can be changed, a name that can be copied, and an object.
        unsafe { msg_send![&self.about, setObject: value, forKey: name] }
    }

    fn put_number(&self, name: &AnyObject, value: f64) {
        // SAFETY: NSNumber makes an object of any number.
        let value: Object = unsafe { msg_send![class!(NSNumber), numberWithDouble: value] };
        self.put(name, &value);
    }

    fn song(&mut self, song: &Song, keep_picture: bool) {
        if !keep_picture {
            // SAFETY: a dictionary that can be changed. A name that isn't in it is passed over.
            unsafe { msg_send![&self.about, removeObjectForKey: &*self.names.picture] }
        }
        for (name, text) in [(&self.names.title, &song.title), (&self.names.artist, &song.artist), (&self.names.album, &song.album)] {
            if let Some(words) = words(text) {
                self.put(name, &words);
            }
        }
    }

    fn picture(&mut self, file: &[u8]) {
        let (Some(image), Some(artwork)) = (AnyClass::get(c"NSImage"), AnyClass::get(c"MPMediaItemArtwork")) else { return };
        // SAFETY: the bytes are copied. An image that can't be read is none, and the block keeps the one it hands out.
        unsafe {
            let data: Object = msg_send![class!(NSData), dataWithBytes: file.as_ptr().cast::<c_void>(), length: file.len()];
            let image: Option<Object> = msg_send![msg_send![image, alloc], initWithData: &*data];
            let Some(image) = image else { return };
            let size: Size = msg_send![&image, size];
            let hand_out = RcBlock::new(move |_: Size| Retained::as_ptr(&image).cast_mut());
            let artwork: Option<Object> = msg_send![msg_send![artwork, alloc], initWithBoundsSize: size, requestHandler: &*hand_out];
            if let Some(artwork) = artwork {
                self.put(&self.names.picture, &artwork);
            }
        }
    }

    fn place(&mut self, status: Status, at: u32, length: u32) {
        let playing = matches!(status, Status::Playing | Status::Loading);
        self.playing.store(playing, Relaxed);
        self.put_number(&self.names.length, f64::from(length) / 1000.0);
        self.put_number(&self.names.place, f64::from(at) / 1000.0);
        // macOS moves the place on by itself. It stands still while a song is loading.
        self.put_number(&self.names.speed, if status == Status::Playing { 1.0 } else { 0.0 });
        let state = match status {
            Status::Idle => STOPPED,
            Status::Paused => PAUSED,
            Status::Playing | Status::Loading => PLAYING,
        };
        self.tell(Some(&self.about), state);
    }

    fn tell(&self, about: Option<&AnyObject>, state: usize) {
        // SAFETY: a dictionary or nothing, which the library copies, and one of its own numbers.
        unsafe {
            let () = msg_send![&self.center, setNowPlayingInfo: about];
            let () = msg_send![&self.center, setPlaybackState: state];
        }
    }
}

/// Passes on what the person presses, from now on.
fn listen(commands: &AnyObject, keys: &UnboundedSender<Ask>, playing: &Arc<AtomicBool>) {
    let on = |command: Object, ask: Box<dyn Fn(NonNull<AnyObject>) -> Ask>| {
        let keys = keys.clone();
        let pressed = RcBlock::new(move |event: NonNull<AnyObject>| -> isize {
            let _ = keys.send(ask(event));
            // `MPRemoteCommandHandlerStatusSuccess`.
            0
        });
        // SAFETY: the library keeps the block, and calls it with an event.
        let _: Object = unsafe { msg_send![&command, addTargetWithHandler: &*pressed] };
    };
    let playing = playing.clone();
    // SAFETY: the library has each of these commands, and the event of the last one says where to go in seconds.
    unsafe {
        on(msg_send![commands, playCommand], Box::new(|_| Ask::Resume));
        on(msg_send![commands, pauseCommand], Box::new(|_| Ask::Pause));
        on(msg_send![commands, stopCommand], Box::new(|_| Ask::Pause));
        on(msg_send![commands, togglePlayPauseCommand], Box::new(move |_| if playing.load(Relaxed) { Ask::Pause } else { Ask::Resume }));
        on(msg_send![commands, nextTrackCommand], Box::new(|_| Ask::Next));
        on(msg_send![commands, previousTrackCommand], Box::new(|_| Ask::Previous));
        on(
            msg_send![commands, changePlaybackPositionCommand],
            Box::new(|event| {
                let seconds: f64 = msg_send![event.as_ref(), positionTime];
                Ask::Seek { ms: (seconds * 1000.0) as u32 }
            }),
        );
    }
}
