//! The drag on Linux: Wayland's own. A drag may only be started with the
//! number of the button press that is still held, which the window library
//! does not tell; so a thread listens for presses itself, on the window's
//! connection. It also hands the files over when the program they are
//! dropped on asks, whether or not the window is being drawn.

#![allow(unsafe_code)]

use crate::actions::linux::clipboard_offers;
use crate::{peer_files, unfinished};
use raw_window_handle::{
    HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle,
    WaylandWindowHandle,
};
use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use wayland_backend::client::{Backend, ObjectId, WaylandError};
use wayland_client::protocol::{
    wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source, wl_pointer, wl_registry,
    wl_seat, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wl_data_device_manager::{DndAction, WlDataDeviceManager};

/// The left mouse button (`BTN_LEFT`).
const LEFT: u32 = 0x110;
/// How long a program may go without reading the list it asked for.
const READ_WITHIN: Duration = Duration::from_secs(10);

/// What the program dropped on may ask for: the types and their bytes.
pub struct Files {
    offers: Vec<(String, Vec<u8>)>,
    /// Files of paired computers are only copied.
    may_move: bool,
}

impl From<peer_files::Files> for Files {
    fn from(offers: peer_files::Files) -> Self {
        Self {
            offers,
            may_move: false,
        }
    }
}

struct Order {
    files: Files,
    /// `false`: the button was already let go.
    back: Sender<io::Result<bool>>,
}

/// The listening thread; it ends, and lets go of the window's connection,
/// when this is dropped, which is before the window goes.
pub struct Starter {
    running: Option<Running>,
}

struct Running {
    orders: Sender<Order>,
    /// Wakes the thread; closed, it ends it.
    wake: PipeWriter,
    thread: JoinHandle<()>,
}

impl Starter {
    /// For this window; without Wayland every drag is refused.
    pub fn new(window: &(impl HasWindowHandle + HasDisplayHandle)) -> Self {
        let display = window.display_handle().map(|h| h.as_raw());
        let surface = window.window_handle().map(|h| h.as_raw());
        let running = match (display, surface) {
            (Ok(RawDisplayHandle::Wayland(d)), Ok(RawWindowHandle::Wayland(w))) => {
                // SAFETY: both belong to the window, which outlives this
                // value, and dropping it waits for the thread.
                unsafe { listen(d, w) }.ok()
            }
            _ => None,
        };
        Self { running }
    }
}

impl Drop for Starter {
    fn drop(&mut self) {
        if let Some(Running {
            orders,
            wake,
            thread,
        }) = self.running.take()
        {
            drop((orders, wake));
            let _ = thread.join();
        }
    }
}

impl super::Start for Starter {
    type Files = Files;

    fn find(paths: Vec<PathBuf>) -> io::Result<Option<Files>> {
        let there: Vec<String> = paths
            .into_iter()
            .filter(|p| p.symlink_metadata().is_ok())
            .filter_map(|p| p.into_os_string().into_string().ok())
            .collect();
        Ok((!there.is_empty()).then(|| Files {
            offers: clipboard_offers(&there, false),
            may_move: true,
        }))
    }

    fn start(&mut self, files: Files) -> io::Result<bool> {
        let gone = || io::Error::other("the desktop has no Wayland drag");
        let running = self.running.as_mut().ok_or_else(gone)?;
        let (back, answer) = mpsc::channel();
        running
            .orders
            .send(Order { files, back })
            .map_err(|_| gone())?;
        running.wake.write_all(&[1])?;
        answer
            .recv_timeout(Duration::from_secs(1))
            .map_err(|_| gone())?
    }
}

/// # Safety
/// The display and the surface stay valid until the thread has ended.
unsafe fn listen(
    display: WaylandDisplayHandle,
    window: WaylandWindowHandle,
) -> io::Result<Running> {
    // SAFETY: the caller keeps the display.
    let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    // SAFETY: the caller keeps the surface.
    let id = unsafe {
        ObjectId::from_ptr(
            wl_surface::WlSurface::interface(),
            window.surface.as_ptr().cast(),
        )
    }
    .map_err(io::Error::other)?;
    let surface = wl_surface::WlSurface::from_id(&conn, id).map_err(io::Error::other)?;
    let (orders, taken) = mpsc::channel();
    let (woken, wake) = io::pipe()?;
    let thread = std::thread::Builder::new()
        .name("drag-out".into())
        .spawn(move || {
            let mut queue = conn.new_event_queue();
            conn.display().get_registry(&queue.handle(), ());
            let mut state = State {
                surface,
                manager: None,
                seats: Vec::new(),
                pressed: None,
                drags: Vec::new(),
            };
            // An error means the connection is gone: nothing can be
            // dragged any more, and the next order says so.
            let _ = serve(&conn, &mut queue, &mut state, &taken, woken);
            state.let_go();
            let _ = conn.flush();
        })?;
    Ok(Running {
        orders,
        wake,
        thread,
    })
}

fn serve(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    orders: &Receiver<Order>,
    mut woken: PipeReader,
) -> io::Result<()> {
    loop {
        queue.dispatch_pending(state).map_err(io::Error::other)?;
        while let Ok(order) = orders.try_recv() {
            let _ = order.back.send(state.start(order.files, &queue.handle()));
        }
        let full = match conn.flush() {
            Ok(()) => false,
            Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => true,
            Err(e) => return Err(io::Error::other(e)),
        };
        // `None`: events arrived meanwhile.
        let Some(reading) = queue.prepare_read() else {
            continue;
        };
        let wait = |fd: i32, events| libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let out = if full { libc::POLLOUT } else { 0 };
        let mut fds = [
            wait(reading.connection_fd().as_raw_fd(), libc::POLLIN | out),
            wait(woken.as_fd().as_raw_fd(), libc::POLLIN),
        ];
        // SAFETY: two entries, as said.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if fds[0].revents & !libc::POLLOUT != 0 {
            match reading.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(io::Error::other(e)),
            }
        } else {
            drop(reading);
        }
        if fds[1].revents != 0 && woken.read(&mut [0; 16])? == 0 {
            return Ok(());
        }
    }
}

/// Writes all of it, also to a pipe that its reader made not to wait: a
/// list cut short would name other files. Gives up when nothing is read
/// for `patience`.
fn send(mut to: File, mut bytes: &[u8], patience: Duration) -> io::Result<()> {
    let fd = to.as_raw_fd();
    // SAFETY: plain calls on an open descriptor.
    let set = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    };
    if !set {
        return Err(io::Error::last_os_error());
    }
    while !bytes.is_empty() {
        match to.write(bytes) {
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut room = libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: one entry, as said.
                match unsafe { libc::poll(&mut room, 1, patience.as_millis() as i32) } {
                    0 => return Err(io::ErrorKind::TimedOut.into()),
                    n if n < 0 => {
                        let e = io::Error::last_os_error();
                        if e.kind() != io::ErrorKind::Interrupted {
                            return Err(e);
                        }
                    }
                    _ => {}
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

struct Seat {
    name: u32,
    seat: wl_seat::WlSeat,
    pointer: Option<wl_pointer::WlPointer>,
}

/// A drag, until it is cancelled or the program dropped on has its files.
struct Drag {
    source: wl_data_source::WlDataSource,
    device: wl_data_device::WlDataDevice,
}

impl Drag {
    fn end(self) {
        self.source.destroy();
        if self.device.version() >= 2 {
            self.device.release();
        }
    }
}

struct State {
    surface: wl_surface::WlSurface,
    manager: Option<WlDataDeviceManager>,
    seats: Vec<Seat>,
    /// The left button's press that is held: its number and seat.
    pressed: Option<(u32, wl_seat::WlSeat)>,
    /// The one that runs, and dropped ones whose files are not read yet.
    drags: Vec<Drag>,
}

impl State {
    fn start(&mut self, files: Files, qh: &QueueHandle<Self>) -> io::Result<bool> {
        let manager = self
            .manager
            .as_ref()
            .ok_or_else(|| io::Error::other("the desktop has no drag and drop"))?;
        let Some((serial, seat)) = &self.pressed else {
            return Ok(false);
        };
        let types: Vec<String> = files.offers.iter().map(|(t, _)| t.clone()).collect();
        let actions = if files.may_move {
            DndAction::Copy | DndAction::Move
        } else {
            DndAction::Copy
        };
        let source = manager.create_data_source(qh, files);
        for t in types {
            source.offer(t);
        }
        if source.version() >= 3 {
            source.set_actions(actions);
        }
        let device = manager.get_data_device(seat, qh, ());
        device.start_drag(Some(&source), &self.surface, None, *serial);
        self.drags.push(Drag { source, device });
        Ok(true)
    }

    fn end(&mut self, source: &wl_data_source::WlDataSource) {
        if let Some(i) = self.drags.iter().position(|d| d.source == *source) {
            self.drags.remove(i).end();
        }
    }

    fn let_go(&mut self) {
        for d in self.drags.drain(..) {
            d.end();
        }
        for s in self.seats.drain(..) {
            s.release();
        }
    }
}

impl Seat {
    fn release(mut self) {
        self.no_pointer();
        if self.seat.version() >= 5 {
            self.seat.release();
        }
    }

    fn no_pointer(&mut self) {
        if let Some(p) = self.pointer.take()
            && p.version() >= 3
        {
            p.release();
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_seat" => state.seats.push(Seat {
                    name,
                    seat: registry.bind(name, version.min(5), qh, ()),
                    pointer: None,
                }),
                "wl_data_device_manager" => {
                    state.manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(i) = state.seats.iter().position(|s| s.name == name) {
                    let gone = state.seats.remove(i);
                    state.pressed.take_if(|(_, s)| *s == gone.seat);
                    gone.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(can),
        } = event
            && let Some(s) = state.seats.iter_mut().find(|s| s.seat == *seat)
        {
            if !can.contains(wl_seat::Capability::Pointer) {
                s.no_pointer();
            } else if s.pointer.is_none() {
                s.pointer = Some(seat.get_pointer(qh, seat.clone()));
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, wl_seat::WlSeat> for State {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        seat: &wl_seat::WlSeat,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            button: LEFT,
            state: pressed,
            ..
        } = event
        {
            state.pressed = (pressed == WEnum::Value(wl_pointer::ButtonState::Pressed))
                .then(|| (serial, seat.clone()));
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, Files> for State {
    fn event(
        state: &mut Self,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        files: &Files,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                if let Some((_, bytes)) = files.offers.iter().find(|(t, _)| *t == mime_type) {
                    // The other program may read slowly, or never. Closing
                    // the window waits for it.
                    let bytes = bytes.clone();
                    let work = unfinished::begin();
                    let _ = std::thread::Builder::new()
                        .name("drag-send".into())
                        .spawn(move || {
                            let _work = work;
                            send(fd.into(), &bytes, READ_WITHIN)
                        });
                }
            }
            wl_data_source::Event::Cancelled | wl_data_source::Event::DndFinished => {
                state.end(source);
            }
            _ => {}
        }
    }
}

/// What others offer (their clipboard, and this drag over this window) is
/// not taken.
impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_device::Event::Selection { id: Some(offer) }
        | wl_data_device::Event::Enter {
            id: Some(offer), ..
        } = event
        {
            offer.destroy();
        }
    }

    wayland_client::event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

delegate_noop!(State: ignore wl_data_offer::WlDataOffer);
delegate_noop!(State: ignore WlDataDeviceManager);

#[cfg(test)]
mod tests {
    use super::super::Start;
    use super::*;

    #[test]
    fn a_long_list_is_sent_whole_to_a_pipe_that_does_not_wait() {
        let (mut from, to) = io::pipe().unwrap();
        let bytes: Vec<u8> = (0..1_000_000u32).map(|i| i as u8).collect();
        let sent = bytes.clone();
        let to = File::from(std::os::fd::OwnedFd::from(to));
        let sender = std::thread::spawn(move || send(to, &sent, Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(100));
        let mut got = Vec::new();
        from.read_to_end(&mut got).unwrap();
        sender.join().unwrap().unwrap();
        assert!(got == bytes);
    }

    #[test]
    fn a_reader_that_never_reads_is_given_up() {
        let (_from, to) = io::pipe().unwrap();
        let to = File::from(std::os::fd::OwnedFd::from(to));
        let e = send(to, &[0; 1_000_000], Duration::from_millis(50)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn the_files_that_are_there_are_offered_as_addresses() {
        let dir = std::env::temp_dir().join(format!("cs-drag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a é.txt");
        std::fs::write(&file, "x").unwrap();
        let found = Starter::find(vec![dir.join("gone"), file, dir.clone()]);
        let Files { offers, may_move } = found.unwrap().unwrap();
        assert!(may_move);
        let base = format!("file://{}", dir.display());
        let list = format!("{base}/a%20%C3%A9.txt\r\n{base}\r\n");
        assert_eq!(offers, [("text/uri-list".to_owned(), list.into_bytes())]);
        assert!(Starter::find(vec![dir.join("gone")]).unwrap().is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
