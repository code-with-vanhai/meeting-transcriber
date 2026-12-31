//! Colours for labels, edits and banners. System colours replace the palette
//! whenever a high-contrast theme is active, so text never loses contrast.

use std::{cell::RefCell, ffi::c_void};

use windows::Win32::{
    Foundation::{COLORREF, LRESULT},
    Graphics::Gdi::{
        CreateSolidBrush, DeleteObject, GetSysColor, GetSysColorBrush, SetBkMode, SetTextColor,
        COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, HBRUSH, HDC,
        TRANSPARENT,
    },
    UI::WindowsAndMessaging::{
        SystemParametersInfoW, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Window,
    Face,
    Card,
    Accent,
    Dim,
    Partial,
    Neutral,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Tones {
    text: u32,
    face: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Palette {
    window: u32,
    face: u32,
    card: u32,
    dim: u32,
    neutral: Tones,
    success: Tones,
    warning: Tones,
    error: Tones,
}

// COLORREF is 0x00BBGGRR; values come from the spec's light palette.
const fn tones(text: u32, face: u32) -> Tones {
    Tones { text, face }
}

const LIGHT: Palette = Palette {
    window: 0x00F6EFEA,
    face: 0x00FFFFFF,
    card: 0x00F8F5F3,
    dim: 0x0079675A,
    neutral: tones(0x002E2016, 0x00FFFFFF),
    success: tones(0x002F6B1E, 0x00E6F4E4),
    warning: tones(0x0000456B, 0x00D6F4FF),
    error: tones(0x002A1DA1, 0x00E9E7FD),
};

const DARK: Palette = Palette {
    window: 0x001F1814,
    face: 0x002B231D,
    card: 0x00332B24,
    dim: 0x00B4A79A,
    neutral: tones(0x00F2EDE8, 0x002B231D),
    success: tones(0x00A1D67F, 0x0028351F),
    warning: tones(0x0072CBF5, 0x0020303A),
    error: tones(0x00808AFF, 0x00282539),
};

struct State {
    palette: Palette,
    brushes: Vec<(u32, HBRUSH)>,
    owned: bool,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State { palette: LIGHT, brushes: Vec::new(), owned: false }) };
}

fn high_contrast() -> bool {
    #[repr(C)]
    struct Scheme {
        size: u32,
        flags: u32,
        name: *mut u16,
    }
    let mut scheme = Scheme {
        size: size_of::<Scheme>() as u32,
        flags: 0,
        name: std::ptr::null_mut(),
    };
    // SAFETY: SPI_GETHIGHCONTRAST writes exactly cbSize bytes into the live struct;
    // HCF_HIGHCONTRASTON is bit 0 of dwFlags.
    unsafe {
        SystemParametersInfoW(
            SYSTEM_PARAMETERS_INFO_ACTION(66),
            scheme.size,
            Some((&mut scheme as *mut Scheme).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && scheme.flags & 1 != 0
    }
}

fn system_palette() -> Palette {
    // SAFETY: pure colour queries with no pointers.
    unsafe {
        let text = GetSysColor(COLOR_WINDOWTEXT);
        let face = GetSysColor(COLOR_BTNFACE);
        let window = GetSysColor(COLOR_WINDOW);
        let dim = GetSysColor(COLOR_GRAYTEXT);
        let accent = GetSysColor(COLOR_HOTLIGHT);
        Palette {
            window,
            face,
            card: window,
            dim: if dim == 0 { text } else { dim },
            neutral: Tones { text, face },
            success: Tones { text, face },
            warning: Tones {
                text: if accent == 0 { text } else { accent },
                face: window,
            },
            error: Tones { text, face },
        }
    }
}

impl Palette {
    fn tones(self, kind: Kind) -> Tones {
        match kind {
            Kind::Success => self.success,
            Kind::Warning => self.warning,
            Kind::Error => self.error,
            _ => Tones {
                text: self.neutral.text,
                face: self.face,
            },
        }
    }

    fn text(self, kind: Kind) -> u32 {
        match kind {
            Kind::Dim | Kind::Partial => self.dim,
            Kind::Neutral => self.neutral.text,
            other => self.tones(other).text,
        }
    }

    fn face(self, kind: Kind) -> u32 {
        match kind {
            Kind::Window => self.window,
            Kind::Card => self.card,
            Kind::Dim | Kind::Partial => self.face,
            other => self.tones(other).face,
        }
    }
}

/// Reloads the palette. Returns true when colours changed and windows must repaint.
pub(super) fn refresh() -> bool {
    let system = high_contrast();
    let palette = if system {
        system_palette()
    } else if super::settings::dark() {
        DARK
    } else {
        LIGHT
    };
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        if !state.brushes.is_empty() && state.palette == palette && state.owned != system {
            return false;
        }
        drop_owned(&mut state);
        let mut brushes = Vec::with_capacity(8);
        for kind in [
            Kind::Window,
            Kind::Face,
            Kind::Card,
            Kind::Dim,
            Kind::Partial,
            Kind::Neutral,
            Kind::Success,
            Kind::Warning,
            Kind::Error,
        ] {
            let color = palette.face(kind);
            if brushes.iter().any(|&(c, _)| c == color) {
                continue;
            }
            // SAFETY: creates or borrows a GDI brush on this thread; never deleted
            // when borrowed from the system.
            let brush = if system {
                // SAFETY: borrows a system brush that is never deleted.
                unsafe {
                    GetSysColorBrush(if color == palette.window {
                        COLOR_WINDOW
                    } else {
                        COLOR_BTNFACE
                    })
                }
            } else {
                // SAFETY: creates a solid brush owned by this module.
                unsafe { CreateSolidBrush(COLORREF(color)) }
            };
            if !brush.0.is_null() {
                brushes.push((color, brush));
            }
        }
        state.brushes = brushes;
        state.owned = !system;
        state.palette = palette;
        true
    })
}

/// Background brush for a kind. Call only after `refresh`.
pub(super) fn brush(kind: Kind) -> HBRUSH {
    STATE.with(|state| {
        let state = state.borrow();
        let color = state.palette.face(kind);
        state
            .brushes
            .iter()
            .find(|(c, _)| *c == color)
            .map_or(HBRUSH::default(), |(_, brush)| *brush)
    })
}

pub(super) fn face_color(kind: Kind) -> u32 {
    STATE.with(|s| s.borrow().palette.face(kind))
}

pub(super) fn mode() -> (bool, bool) {
    STATE.with(|s| {
        let state = s.borrow();
        (state.palette == DARK, !state.owned)
    })
}

/// Text colour for a kind; call only after `refresh`.
pub(super) fn text_color(kind: Kind) -> u32 {
    if kind == Kind::Accent {
        return super::chrome::palette().accent;
    }
    STATE.with(|s| s.borrow().palette.text(kind))
}

/// Replies to a WM_CTLCOLOR message: transparent text in `text` colour over `face`.
pub(super) fn ctl_color(hdc: HDC, face: Kind, text: Kind) -> LRESULT {
    // SAFETY: hdc is the one Windows passed with the message being handled.
    unsafe {
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(text_color(text)));
        LRESULT(brush(face).0 as isize)
    }
}

fn drop_owned(state: &mut State) {
    // SAFETY: only brushes this module created are deleted; the palette is being
    // replaced or the message loop has ended, so nothing paints with them again.
    unsafe {
        if state.owned {
            for (_, brush) in state.brushes.drain(..) {
                let _ = DeleteObject(brush.into());
            }
        }
        state.brushes.clear();
    }
}

/// Frees owned brushes once no window can paint with them.
pub(super) fn flush() {
    STATE.with(|state| drop_owned(&mut state.borrow_mut()));
}
