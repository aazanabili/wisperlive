//! Global shortcut parser for Win32 (`RegisterHotKey`) and Linux/X11 (`XGrabKey`).
//!
//! Pure string-to-keycode translation matching Python `windows_hotkey.py` and
//! `linux_hotkey.py` parity with zero FFI or OS calls.

use std::fmt;

/// Win32 `RegisterHotKey` modifier flags (`windows_hotkey.py` L22-27).
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

/// X11 modifier masks (`linux_hotkey.py` L22-27).
pub const X11_SHIFT_MASK: u32 = 1 << 0;
pub const X11_LOCK_MASK: u32 = 1 << 1;
pub const X11_CONTROL_MASK: u32 = 1 << 2;
pub const X11_ALT_MASK: u32 = 1 << 3;
pub const X11_NUMLOCK_MASK: u32 = 1 << 4;
pub const X11_SUPER_MASK: u32 = 1 << 6;

const KEYSYM_F1: u64 = 0xFFBE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutParseError {
    Empty,
    MultipleNonModifiers,
    MissingNonModifier,
    UnsupportedKey(String),
}

impl fmt::Display for ShortcutParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("Enter a shortcut"),
            Self::MultipleNonModifiers => {
                formatter.write_str("A shortcut can contain only one non-modifier key")
            }
            Self::MissingNonModifier => {
                formatter.write_str("Add a non-modifier key to the shortcut")
            }
            Self::UnsupportedKey(key) => {
                write!(formatter, "Unsupported shortcut key: {key}")
            }
        }
    }
}

impl std::error::Error for ShortcutParseError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWin32Shortcut {
    pub modifiers: u32,
    pub virtual_key: u32,
    pub key_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedX11Shortcut {
    pub modifiers: u32,
    pub keysym: u64,
    pub key_name: String,
}

/// All CapsLock/NumLock modifier combinations for `XGrabKey` parity (`linux_hotkey.py` L253).
pub fn x11_grab_masks(base_modifiers: u32) -> [u32; 4] {
    [
        base_modifiers,
        base_modifiers | X11_LOCK_MASK,
        base_modifiers | X11_NUMLOCK_MASK,
        base_modifiers | X11_LOCK_MASK | X11_NUMLOCK_MASK,
    ]
}

/// Parse `"Ctrl+Shift+Space"` into Win32 `RegisterHotKey` flags (`MOD_NOREPEAT` set).
pub fn parse_win32_shortcut(shortcut: &str) -> Result<ParsedWin32Shortcut, ShortcutParseError> {
    let mut modifiers = 0_u32;
    let mut key_name: Option<String> = None;

    for part in split_shortcut_parts(shortcut)? {
        if let Some(flag) = win32_modifier(&part) {
            modifiers |= flag;
            continue;
        }
        if key_name.is_some() {
            return Err(ShortcutParseError::MultipleNonModifiers);
        }
        key_name = Some(part);
    }

    let raw_key = key_name.ok_or(ShortcutParseError::MissingNonModifier)?;
    let virtual_key = win32_virtual_key(&raw_key).ok_or_else(|| unsupported_key_error(&raw_key))?;
    Ok(ParsedWin32Shortcut {
        modifiers: modifiers | MOD_NOREPEAT,
        virtual_key,
        key_name: raw_key,
    })
}

/// Parse `"Ctrl+Alt+Space"` into X11 `(state_mask, keysym)`.
pub fn parse_x11_shortcut(shortcut: &str) -> Result<ParsedX11Shortcut, ShortcutParseError> {
    let mut modifiers = 0_u32;
    let mut key_name: Option<String> = None;

    for part in split_shortcut_parts(shortcut)? {
        if let Some(flag) = x11_modifier(&part) {
            modifiers |= flag;
            continue;
        }
        if key_name.is_some() {
            return Err(ShortcutParseError::MultipleNonModifiers);
        }
        key_name = Some(part);
    }

    let raw_key = key_name.ok_or(ShortcutParseError::MissingNonModifier)?;
    let keysym = x11_keysym(&raw_key).ok_or_else(|| unsupported_key_error(&raw_key))?;
    Ok(ParsedX11Shortcut {
        modifiers,
        keysym,
        key_name: raw_key,
    })
}

fn split_shortcut_parts(shortcut: &str) -> Result<Vec<String>, ShortcutParseError> {
    let parts: Vec<String> = shortcut
        .split('+')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(ShortcutParseError::Empty);
    }
    Ok(parts)
}

fn unsupported_key_error(raw: &str) -> ShortcutParseError {
    let clean: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_graphic())
        .take(24)
        .collect();
    ShortcutParseError::UnsupportedKey(clean)
}

fn win32_modifier(name: &str) -> Option<u32> {
    match name {
        "alt" => Some(MOD_ALT),
        "ctrl" | "control" => Some(MOD_CONTROL),
        "shift" => Some(MOD_SHIFT),
        "windows" | "win" => Some(MOD_WIN),
        _ => None,
    }
}

fn x11_modifier(name: &str) -> Option<u32> {
    match name {
        "shift" => Some(X11_SHIFT_MASK),
        "control" | "ctrl" => Some(X11_CONTROL_MASK),
        "alt" => Some(X11_ALT_MASK),
        "super" | "windows" | "win" => Some(X11_SUPER_MASK),
        _ => None,
    }
}

fn win32_virtual_key(name: &str) -> Option<u32> {
    if let Some(vk) = common_win32_vk(name) {
        return Some(vk);
    }
    if name.len() == 1 {
        let ch = name.as_bytes()[0];
        if ch.is_ascii_alphanumeric() {
            return Some(u32::from(ch.to_ascii_uppercase()));
        }
    }
    if let Some(rest) = name.strip_prefix('f') {
        if let Ok(number) = rest.parse::<u32>() {
            if (1..=24).contains(&number) {
                return Some(0x70 + number - 1);
            }
        }
    }
    None
}

fn x11_keysym(name: &str) -> Option<u64> {
    if let Some(sym) = common_x11_keysym(name) {
        return Some(sym);
    }
    if name.len() == 1 {
        let ch = name.as_bytes()[0];
        if ch.is_ascii_alphanumeric() {
            return Some(u64::from(ch.to_ascii_lowercase()));
        }
    }
    if let Some(rest) = name.strip_prefix('f') {
        if let Ok(number) = rest.parse::<u64>() {
            if (1..=35).contains(&number) {
                return Some(KEYSYM_F1 + number - 1);
            }
        }
    }
    None
}

fn common_win32_vk(name: &str) -> Option<u32> {
    match name {
        "backspace" => Some(0x08),
        "tab" => Some(0x09),
        "enter" | "return" => Some(0x0D),
        "pause" => Some(0x13),
        "caps_lock" | "capslock" => Some(0x14),
        "escape" | "esc" => Some(0x1B),
        "space" => Some(0x20),
        "page_up" | "pageup" | "prior" => Some(0x21),
        "page_down" | "pagedown" | "next" => Some(0x22),
        "end" => Some(0x23),
        "home" => Some(0x24),
        "left" => Some(0x25),
        "up" => Some(0x26),
        "right" => Some(0x27),
        "down" => Some(0x28),
        "print_screen" | "printscreen" => Some(0x2C),
        "insert" => Some(0x2D),
        "delete" | "del" => Some(0x2E),
        "semicolon" | ";" => Some(0xBA),
        "equal" | "equals" | "=" => Some(0xBB),
        "comma" | "," => Some(0xBC),
        "minus" | "-" => Some(0xBD),
        "period" | "." => Some(0xBE),
        "slash" | "/" => Some(0xBF),
        "grave" | "backquote" | "`" => Some(0xC0),
        "left_bracket" | "[" => Some(0xDB),
        "backslash" | "\\" => Some(0xDC),
        "right_bracket" | "]" => Some(0xDD),
        "apostrophe" | "quote" | "'" => Some(0xDE),
        _ => None,
    }
}

fn common_x11_keysym(name: &str) -> Option<u64> {
    match name {
        "backspace" => Some(0xFF08),
        "tab" => Some(0xFF09),
        "enter" | "return" => Some(0xFF0D),
        "pause" => Some(0xFF13),
        "caps_lock" | "capslock" => Some(0xFFE5),
        "escape" | "esc" => Some(0xFF1B),
        "space" => Some(0x0020),
        "page_up" | "pageup" | "prior" => Some(0xFF55),
        "page_down" | "pagedown" | "next" => Some(0xFF56),
        "end" => Some(0xFF57),
        "home" => Some(0xFF50),
        "left" => Some(0xFF51),
        "up" => Some(0xFF52),
        "right" => Some(0xFF53),
        "down" => Some(0xFF54),
        "print_screen" | "printscreen" => Some(0xFF61),
        "insert" => Some(0xFF63),
        "delete" | "del" => Some(0xFFFF),
        "semicolon" | ";" => Some(0x003B),
        "equal" | "equals" | "=" => Some(0x003D),
        "comma" | "," => Some(0x002C),
        "minus" | "-" => Some(0x002D),
        "period" | "." => Some(0x002E),
        "slash" | "/" => Some(0x002F),
        "grave" | "backquote" | "`" => Some(0x0060),
        "left_bracket" | "[" => Some(0x005B),
        "backslash" | "\\" => Some(0x005C),
        "right_bracket" | "]" => Some(0x005D),
        "apostrophe" | "quote" | "'" => Some(0x0027),
        _ => None,
    }
}
