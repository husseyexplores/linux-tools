//! Colors are the terminal's own 16 ANSI colors, so whatever theme the terminal uses
//! (Omarchy sets one for alacritty, kitty and ghostty) applies here too.

use ratatui::style::{Color, Modifier, Style};

pub struct Theme {
    pub mono: bool,
}

/// Identifier colors; red and yellow are left for priorities.
const IDENT: [Color; 6] = [Color::Cyan, Color::Magenta, Color::Blue, Color::Green, Color::LightCyan, Color::LightMagenta];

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
    pub fn sel(&self) -> Style {
        Style::new().add_modifier(Modifier::REVERSED)
    }
    pub fn hit(&self) -> Style {
        if self.mono {
            Style::new().add_modifier(Modifier::UNDERLINED | Modifier::BOLD)
        } else {
            Style::new().fg(Color::Black).bg(Color::Yellow)
        }
    }
    pub fn chip(&self) -> Style {
        self.c(Color::Cyan).add_modifier(Modifier::BOLD)
    }
    /// Journal priority: 0-2 critical, 3 error, 4 warning, 5 notice, 6 info, 7 debug.
    pub fn prio(&self, p: u8) -> Style {
        match p {
            0..=2 if !self.mono => Style::new().fg(Color::Black).bg(Color::Red).add_modifier(Modifier::BOLD),
            0..=2 => Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED),
            3 => self.c(Color::Red).add_modifier(Modifier::BOLD),
            4 => self.warn(),
            5 => Style::new().add_modifier(Modifier::BOLD),
            7 => self.dim(),
            _ => Style::new(),
        }
    }
    /// A stable color per identifier, so mixed logs are easier to follow.
    pub fn ident(&self, name: &str) -> Style {
        // Hash the name without the [pid].
        let key = name.split('[').next().unwrap_or(name);
        let h = key.bytes().fold(0x811c9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x01000193));
        self.c(IDENT[h as usize % IDENT.len()])
    }
    pub fn active(&self, state: &str) -> Style {
        match state {
            "active" | "reloading" => self.ok(),
            "failed" => self.bad(),
            "activating" | "deactivating" | "refreshing" => self.warn(),
            _ => self.dim(),
        }
    }
}
