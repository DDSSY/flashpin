use thiserror::Error;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};

#[derive(Debug, Error)]
pub enum InputHookError {
    #[error("failed to register hotkey id={id}: {source}")]
    RegisterFailed {
        id: i32,
        #[source]
        source: windows::core::Error,
    },
}

pub type Result<T> = std::result::Result<T, InputHookError>;

/// Modifier flags for Win32 `RegisterHotKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub no_repeat: bool,
}

impl Modifiers {
    pub const fn ctrl_alt() -> Self {
        Self {
            ctrl: true,
            alt: true,
            shift: false,
            win: false,
            no_repeat: true,
        }
    }

    pub fn to_win32(self) -> HOT_KEY_MODIFIERS {
        let mut flags = HOT_KEY_MODIFIERS(0);
        if self.ctrl {
            flags |= MOD_CONTROL;
        }
        if self.alt {
            flags |= MOD_ALT;
        }
        if self.shift {
            flags |= MOD_SHIFT;
        }
        if self.win {
            flags |= MOD_WIN;
        }
        if self.no_repeat {
            flags |= MOD_NOREPEAT;
        }
        flags
    }
}

/// Global hotkey definition (`RegisterHotKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub id: i32,
    pub modifiers: Modifiers,
    pub vk: u32,
}

/// RAII handle that unregisters the global hotkey on drop.
pub struct RegisteredHotkey {
    id: i32,
}

impl RegisteredHotkey {
    pub fn register(hotkey: Hotkey) -> Result<Self> {
        unsafe {
            RegisterHotKey(None, hotkey.id, hotkey.modifiers.to_win32(), hotkey.vk).map_err(
                |source| InputHookError::RegisterFailed {
                    id: hotkey.id,
                    source,
                },
            )?;
        }
        Ok(Self { id: hotkey.id })
    }

    pub fn id(&self) -> i32 {
        self.id
    }
}

impl Drop for RegisteredHotkey {
    fn drop(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(None, self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_bits_combine_correctly() {
        let mods = Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
            win: false,
            no_repeat: true,
        };
        let bits = mods.to_win32();
        assert_eq!(bits, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT);
    }
}
