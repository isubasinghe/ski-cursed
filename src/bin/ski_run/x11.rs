use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::ptr;

const SOURCE_WIDTH: usize = 320;
const SOURCE_HEIGHT: usize = 200;
const SCALE: usize = 3;
const WIDTH: usize = SOURCE_WIDTH * SCALE;
const HEIGHT: usize = SOURCE_HEIGHT * SCALE;

const FALSE: c_int = 0;
const Z_PIXMAP: c_int = 2;
const CLIENT_MESSAGE: c_int = 33;
const DESTROY_NOTIFY: c_int = 17;
const EXPOSURE_MASK: c_long = 1 << 15;
const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;

type Display = c_void;
type Visual = c_void;
type XImage = c_void;
type GC = *mut c_void;
type Window = c_ulong;
type Atom = c_ulong;

#[repr(C)]
#[derive(Clone, Copy)]
union XClientMessageData {
    bytes: [c_char; 20],
    shorts: [i16; 10],
    longs: [c_long; 5],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XClientMessageEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    message_type: Atom,
    format: c_int,
    data: XClientMessageData,
}

#[repr(C)]
union XEvent {
    event_type: c_int,
    client_message: XClientMessageEvent,
    // XEvent is a 24-long union (192 bytes on 64-bit Xlib).
    padding: [c_long; 24],
}

#[link(name = "X11")]
unsafe extern "C" {
    fn XOpenDisplay(name: *const c_char) -> *mut Display;
    fn XDefaultScreen(display: *mut Display) -> c_int;
    fn XRootWindow(display: *mut Display, screen: c_int) -> Window;
    fn XBlackPixel(display: *mut Display, screen: c_int) -> c_ulong;
    fn XDefaultVisual(display: *mut Display, screen: c_int) -> *mut Visual;
    fn XDefaultDepth(display: *mut Display, screen: c_int) -> c_int;
    fn XCreateSimpleWindow(
        display: *mut Display,
        parent: Window,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
        border_width: c_uint,
        border: c_ulong,
        background: c_ulong,
    ) -> Window;
    fn XStoreName(display: *mut Display, window: Window, name: *const c_char) -> c_int;
    fn XSelectInput(display: *mut Display, window: Window, mask: c_long) -> c_int;
    fn XInternAtom(display: *mut Display, name: *const c_char, only_if_exists: c_int) -> Atom;
    fn XSetWMProtocols(
        display: *mut Display,
        window: Window,
        protocols: *mut Atom,
        count: c_int,
    ) -> c_int;
    fn XMapWindow(display: *mut Display, window: Window) -> c_int;
    fn XCreateGC(display: *mut Display, window: Window, mask: c_ulong, values: *mut c_void) -> GC;
    fn XCreateImage(
        display: *mut Display,
        visual: *mut Visual,
        depth: c_uint,
        format: c_int,
        offset: c_int,
        data: *mut c_char,
        width: c_uint,
        height: c_uint,
        bitmap_pad: c_int,
        bytes_per_line: c_int,
    ) -> *mut XImage;
    fn XPutImage(
        display: *mut Display,
        window: Window,
        gc: GC,
        image: *mut XImage,
        source_x: c_int,
        source_y: c_int,
        destination_x: c_int,
        destination_y: c_int,
        width: c_uint,
        height: c_uint,
    ) -> c_int;
    fn XPending(display: *mut Display) -> c_int;
    fn XNextEvent(display: *mut Display, event: *mut XEvent) -> c_int;
    fn XFlush(display: *mut Display) -> c_int;
    fn XFreeGC(display: *mut Display, gc: GC) -> c_int;
    fn XDestroyWindow(display: *mut Display, window: Window) -> c_int;
    fn XCloseDisplay(display: *mut Display) -> c_int;
}

pub struct WindowDisplay {
    display: *mut Display,
    window: Window,
    gc: GC,
    image: *mut XImage,
    pixels: Vec<u32>,
    delete_atom: Atom,
    open: bool,
    seen_visible_doom_frame: bool,
}

impl WindowDisplay {
    pub fn new() -> Result<Self, String> {
        let display = unsafe { XOpenDisplay(ptr::null()) };
        if display.is_null() {
            return Err("cannot open the X11 display (is DISPLAY set?)".to_owned());
        }

        let screen = unsafe { XDefaultScreen(display) };
        let root = unsafe { XRootWindow(display, screen) };
        let black = unsafe { XBlackPixel(display, screen) };
        let window = unsafe {
            XCreateSimpleWindow(
                display,
                root,
                0,
                0,
                WIDTH as c_uint,
                HEIGHT as c_uint,
                0,
                black,
                black,
            )
        };
        if window == 0 {
            unsafe { XCloseDisplay(display) };
            return Err("cannot create the X11 progress window".to_owned());
        }

        let title = CString::new("PureDOOM - Wasm-SKI").expect("static window title");
        let delete_name = CString::new("WM_DELETE_WINDOW").expect("static X11 atom");
        unsafe {
            XStoreName(display, window, title.as_ptr());
            XSelectInput(display, window, EXPOSURE_MASK | STRUCTURE_NOTIFY_MASK);
        }
        let mut delete_atom = unsafe { XInternAtom(display, delete_name.as_ptr(), FALSE) };
        unsafe {
            XSetWMProtocols(display, window, &mut delete_atom, 1);
            XMapWindow(display, window);
        }

        let gc = unsafe { XCreateGC(display, window, 0, ptr::null_mut()) };
        let mut pixels = vec![0xff00_0000; WIDTH * HEIGHT];
        let visual = unsafe { XDefaultVisual(display, screen) };
        let depth = unsafe { XDefaultDepth(display, screen) };
        let image = unsafe {
            XCreateImage(
                display,
                visual,
                depth as c_uint,
                Z_PIXMAP,
                0,
                pixels.as_mut_ptr().cast(),
                WIDTH as c_uint,
                HEIGHT as c_uint,
                32,
                (WIDTH * 4) as c_int,
            )
        };
        if gc.is_null() || image.is_null() {
            unsafe {
                if !gc.is_null() {
                    XFreeGC(display, gc);
                }
                XDestroyWindow(display, window);
                XCloseDisplay(display);
            }
            return Err("cannot create the X11 framebuffer".to_owned());
        }

        let mut result = Self {
            display,
            window,
            gc,
            image,
            pixels,
            delete_atom,
            open: true,
            seen_visible_doom_frame: false,
        };
        result.present();
        Ok(result)
    }

    pub fn update(&mut self, steps: u64, source: Option<&[u32]>) -> bool {
        let has_doom_frame =
            source.is_some_and(|pixels| pixels.len() == SOURCE_WIDTH * SOURCE_HEIGHT);
        let has_visible_doom_frame = source.is_some_and(|pixels| {
            pixels.len() == SOURCE_WIDTH * SOURCE_HEIGHT
                && pixels.iter().any(|pixel| pixel & 0x00ff_ffff != 0)
        });
        if has_visible_doom_frame {
            let source = source.expect("a ready framebuffer has pixels");
            for y in 0..HEIGHT {
                let source_row = (y / SCALE) * SOURCE_WIDTH;
                let destination_row = y * WIDTH;
                for x in 0..WIDTH {
                    self.pixels[destination_row + x] = source[source_row + x / SCALE];
                }
            }
            self.seen_visible_doom_frame = true;
        } else if !self.seen_visible_doom_frame {
            // `screens[0]` is null through much of doom_init. Keep the window
            // or has no usable palette yet. Keep the window visibly alive
            // during that phase instead of showing an ambiguous black frame.
            self.pixels.fill(0xff08_0c18);
            let sweep = ((steps / 100_000) as usize * 13) % WIDTH;
            for y in 0..HEIGHT - 42 {
                for x in (0..WIDTH).step_by(48) {
                    self.pixels[y * WIDTH + x] = 0xff10_1930;
                }
                for dx in 0..10 {
                    let x = (sweep + dx) % WIDTH;
                    self.pixels[y * WIDTH + x] = 0xff14_3150 + ((dx as u32) << 8);
                }
            }
        }

        // A ten-million-reduction activity bar remains visible even once the
        // actual DOOM screen appears. It deliberately wraps rather than
        // pretending that we know doom_init's final reduction count.
        let left = 24usize;
        let right = WIDTH - 24;
        let top = HEIGHT - 30;
        let bottom = HEIGHT - 14;
        for y in top..bottom {
            self.pixels[y * WIDTH + left..y * WIDTH + right].fill(0xff18_2030);
        }
        let phase = (steps % 10_000_000) as usize;
        let filled = left + (right - left) * phase / 10_000_000;
        for y in top + 3..bottom - 3 {
            self.pixels[y * WIDTH + left..y * WIDTH + filled].fill(0xff22_c7a9);
        }
        let state = if has_visible_doom_frame || self.seen_visible_doom_frame {
            "Live DOOM framebuffer"
        } else if has_doom_frame {
            "Initializing - framebuffer is still black"
        } else {
            "Initializing - no DOOM framebuffer yet"
        };
        let title = CString::new(format!("PureDOOM - {state} - {steps} SKI reductions"))
            .expect("step title has no NUL");
        unsafe { XStoreName(self.display, self.window, title.as_ptr()) };
        self.present();
        self.open
    }

    pub fn wait(&mut self) {
        while self.open {
            self.present();
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    }

    fn present(&mut self) {
        unsafe {
            XPutImage(
                self.display,
                self.window,
                self.gc,
                self.image,
                0,
                0,
                0,
                0,
                WIDTH as c_uint,
                HEIGHT as c_uint,
            );
            XFlush(self.display);
            while XPending(self.display) > 0 {
                let mut event = XEvent { padding: [0; 24] };
                XNextEvent(self.display, &mut event);
                let event_type = event.event_type;
                let delete_requested = event_type == CLIENT_MESSAGE
                    && event.client_message.data.longs[0] as Atom == self.delete_atom;
                if event_type == DESTROY_NOTIFY || delete_requested {
                    self.open = false;
                }
            }
        }
    }
}

impl Drop for WindowDisplay {
    fn drop(&mut self) {
        // XCreateImage merely borrows the Vec's data pointer here. Deliberately
        // do not call XDestroyImage: its default destructor would call free(3)
        // on Rust-owned memory. XCloseDisplay releases the server resources; the
        // tiny client-side XImage descriptor is allowed to die with the process.
        unsafe {
            XFreeGC(self.display, self.gc);
            XDestroyWindow(self.display, self.window);
            XCloseDisplay(self.display);
        }
    }
}
