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
}
