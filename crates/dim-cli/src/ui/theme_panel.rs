use crate::ui::i18n::{t, tf};
use crate::ui::list_panel::{Event, Item, ListPanel};
use crate::ui::prompts::Effect;
use crate::ui::terminal::KeyEvent;
use crate::ui::theme::themes::THEMES;
use crate::ui::theme::{Appearance, ColorMode, Palette};

pub const SYSTEM: &str = "system";
const HINT: &str = "↑↓ preview · Enter apply · Esc cancel";

pub fn entries(mode: ColorMode, appearance: Appearance) -> Vec<(&'static str, &'static str)> {
    let mut list = vec![(SYSTEM, "System")];
    if matches!(mode, ColorMode::TrueColor | ColorMode::Ansi256) {
        let dark = matches!(appearance, Appearance::Dark);
        list.extend(
            THEMES
                .iter()
                .filter(|t| t.dark == dark)
                .map(|t| (t.id, t.label)),
        );
    }
    list
}

pub struct ThemePanel {
    list: ListPanel,
    original: String,
}

impl ThemePanel {
    pub fn new(mode: ColorMode, appearance: Appearance, active: &str) -> Self {
        let entries = entries(mode, appearance);
        let mut list = ListPanel::new("Theme", HINT, "", "", "", false).without_filter();
        list.set_items(
            Ok(entries
                .iter()
                .map(|(id, label)| Item::new(*id, t(label), ""))
                .collect()),
            Some(active),
        );
        Self {
            list,
            original: active.to_owned(),
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.list.paste(text);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Effect {
        let before = self.list.selected_id();
        match self.list.handle_key(key) {
            Event::Close => Effect::ThemeRestore(self.original.clone()),
            Event::Pick { id, .. } => Effect::ThemeApply(id),
            Event::None | Event::Refresh => {
                let now = self.list.selected_id();
                match now {
                    Some(id) if now != before => Effect::ThemePreview(id),
                    _ => Effect::None,
                }
            }
        }
    }

    pub fn render(&self, width: usize, rows: usize, p: &Palette) -> Vec<String> {
        self.list.render(width, rows, p)
    }
}

pub fn label_of(id: &str) -> &'static str {
    THEMES
        .iter()
        .find(|theme| theme.id == id)
        .map_or(t("System"), |theme| theme.label)
}

pub fn saved_theme_id(home: &std::path::Path) -> Option<String> {
    crate::ui::config::read(home, "themeId")?
        .as_str()
        .map(str::to_owned)
}

pub fn save_theme_id(home: &std::path::Path, id: &str) -> Option<String> {
    crate::ui::config::write(home, "themeId", id.into())
        .map(|e| tf("Could not save the theme: {error}", &[("error", &e)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::Theme;

    #[test]
    fn a_terminal_gets_system_and_the_themes_of_its_background_family() {
        let dark = entries(ColorMode::TrueColor, Appearance::Dark);
        assert_eq!(dark.first(), Some(&(SYSTEM, "System")));
        assert_eq!(dark.len(), 11);
        assert!(dark.iter().any(|(id, _)| *id == "dim-dark"));
        assert!(!dark.iter().any(|(id, _)| *id == "dim-light"));
        assert!(dark.contains(&("xiguasay", "Watermelon Sugar")));
        assert_eq!(label_of("xiguasay"), "Watermelon Sugar");
        let panel = ThemePanel::new(ColorMode::TrueColor, Appearance::Dark, "xiguasay");
        let theme = Theme::named("xiguasay", ColorMode::TrueColor, Appearance::Dark, None);
        let rendered = panel.render(80, 20, &theme.palette).join("\n");
        assert!(rendered.contains("Watermelon Sugar"));
        assert!(!rendered.contains("XiguaSay"));
        let light = entries(ColorMode::Ansi256, Appearance::Light);
        assert!(light.iter().any(|(id, _)| *id == "dim-light"));
        assert_eq!(entries(ColorMode::Ansi16, Appearance::Dark).len(), 1);
        let system = Theme::system(ColorMode::TrueColor, Appearance::Light, None);
        let named = Theme::named("dim-dark", ColorMode::TrueColor, Appearance::Light, None);
        assert_eq!(named.palette, system.palette);
        let own = Theme::named("dim-dark", ColorMode::TrueColor, Appearance::Dark, None);
        assert_ne!(
            own.palette,
            Theme::system(ColorMode::TrueColor, Appearance::Dark, None).palette
        );
    }
}
