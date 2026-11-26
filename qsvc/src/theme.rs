//! Colors are the terminal's own 16 ANSI colors, so whatever theme the terminal uses
//! (Omarchy sets one for alacritty, kitty and ghostty) applies here too.

use ratatui::style::{Color, Modifier, Style};

pub struct Theme {
    pub mono: bool,
}

impl Theme {
    fn c(&self, c: Color) -> Style {
        if self.mono {
            Style::new()
        } else {
            Style::new().fg(c)
        }
    }
    pub fn dim(&self) -> Style {
        if self.mono {
            Style::new().add_modifier(Modifier::DIM)
        } else {
            Style::new().fg(Color::DarkGray)
        }
    }
    pub fn accent(&self) -> Style {
        self.c(Color::Blue).add_modifier(Modifier::BOLD)
    }
    pub fn ok(&self) -> Style {
        self.c(Color::Green)
    }
    pub fn warn(&self) -> Style {
        self.c(Color::Yellow)
    }
    pub fn bad(&self) -> Style {
        self.c(Color::Red).add_modifier(Modifier::BOLD)
    }
    pub fn info(&self) -> Style {
        self.c(Color::Cyan)
    }
    pub fn magenta(&self) -> Style {
        self.c(Color::Magenta)
    }
    pub fn border(&self) -> Style {
        self.dim()
    }
    pub fn sel(&self) -> Style {
        Style::new().add_modifier(Modifier::REVERSED)
    }
    pub fn active(&self, state: &str) -> Style {
        match state {
            "active" | "reloading" => self.ok(),
            "failed" => self.bad(),
            "activating" | "deactivating" | "refreshing" => self.warn(),
            _ => self.dim(),
        }
    }
    pub fn file_state(&self, s: &str) -> Style {
        match s {
            "enabled" | "enabled-runtime" | "alias" => self.ok(),
            "masked" | "masked-runtime" | "bad" => self.bad(),
            "static" | "indirect" | "generated" | "transient" => self.info(),
            _ => self.dim(),
        }
    }
    /// Journal priority: 0-3 error, 4 warning, 5 notice, 6 info, 7 debug.
    pub fn prio(&self, p: u8) -> Style {
        match p {
            0..=3 => self.bad(),
            4 => self.warn(),
            5 => Style::new().add_modifier(Modifier::BOLD),
            7 => self.dim(),
            _ => Style::new(),
        }
    }
}
