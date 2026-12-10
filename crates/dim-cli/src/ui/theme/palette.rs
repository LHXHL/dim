#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    TrueColor,
    Ansi256,
    Ansi16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    pub accent: String,
    pub on_accent: String,
    pub user: String,
    pub keybind: String,
    pub activity: String,
    pub text: String,
    pub text_soft: String,
    pub muted: String,
    pub faint: String,
    pub success: String,
    pub warning: String,
    pub danger: String,
    pub permission_read: String,
    pub permission_write: String,
    pub permission_full: String,
    pub diff_add: Option<String>,
    pub diff_remove: Option<String>,
    pub tool_hover: Option<String>,
    pub highlight: String,
    pub border: String,
    pub surface: Option<String>,
    pub scroll_thumb: String,
    pub scroll_track: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodePalette {
    pub keyword: String,
    pub string: String,
    pub number: String,
    pub comment: String,
    pub func: String,
    pub type_: String,
    pub constant: String,
    pub operator: String,
    pub punctuation: String,
}

pub struct LightRamp {
    pub yellow: &'static str,
    pub green: &'static str,
    pub blue: &'static str,
    pub cyan: &'static str,
    pub red: &'static str,
    pub muted: &'static str,
    pub faint: &'static str,
}

pub const LIGHT_RAMP: LightRamp = LightRamp {
    yellow: "#854d0e",
    green: "#3f6212",
    blue: "#1e40af",
    cyan: "#155e75",
    red: "#991b1b",
    muted: "#5b5b64",
    faint: "#82828e",
};

pub fn light_ramp_applies(mode: ColorMode, appearance: Appearance) -> bool {
    appearance == Appearance::Light && mode != ColorMode::Ansi16
}

pub fn terminal_palette(mode: ColorMode, appearance: Appearance) -> Palette {
    let own = |spec: &str| spec.to_owned();
    let (thumb, track) = match appearance {
        Appearance::Dark => ("ansi:243", "ansi:236"),
        Appearance::Light => ("ansi:248", "ansi:254"),
    };
    let light = light_ramp_applies(mode, appearance);
    let slot = |ansi: &str, ramp: &'static str| own(if light { ramp } else { ansi });
    Palette {
        accent: slot("ansi:3", LIGHT_RAMP.yellow),
        on_accent: own(if light { "#ffffff" } else { "ansi:0" }),
        user: slot("ansi:2", LIGHT_RAMP.green),
        keybind: slot("ansi:4", LIGHT_RAMP.blue),
        activity: own(match (mode, appearance) {
            (ColorMode::Ansi16, _) => "ansi:12",
            (_, Appearance::Light) => "#0369a1",
            (ColorMode::TrueColor, Appearance::Dark) => "#38bdf8",
            (ColorMode::Ansi256, Appearance::Dark) => "ansi:75",
        }),
        text: own("default"),
        text_soft: own("default"),
        muted: slot("dim", LIGHT_RAMP.muted),
        faint: slot("ansi:8", LIGHT_RAMP.faint),
        success: slot("ansi:2", LIGHT_RAMP.green),
        warning: slot("ansi:3", LIGHT_RAMP.yellow),
        danger: slot("ansi:1", LIGHT_RAMP.red),
        permission_read: own(match (mode, appearance) {
            (ColorMode::TrueColor, Appearance::Dark) => "#75d8e3",
            (_, Appearance::Light) if light => LIGHT_RAMP.cyan,
            _ => "ansi:6",
        }),
        permission_write: own(match (mode, appearance) {
            (ColorMode::TrueColor, Appearance::Dark) => "#b18bff",
            (_, Appearance::Light) if light => "#6b21a8",
            _ => "ansi:5",
        }),
        permission_full: own(match (mode, appearance) {
            (ColorMode::TrueColor, Appearance::Dark) => "#ffcc00",
            (_, Appearance::Light) if light => LIGHT_RAMP.yellow,
            _ => "ansi:3",
        }),
        diff_add: match (mode, appearance) {
            (ColorMode::Ansi16, _) => None,
            (ColorMode::Ansi256, Appearance::Dark) => Some(own("ansi:22")),
            (ColorMode::Ansi256, Appearance::Light) => Some(own("ansi:194")),
            (_, Appearance::Dark) => Some(own("#182719")),
            (_, Appearance::Light) => Some(own("#edf5e7")),
        },
        diff_remove: match (mode, appearance) {
            (ColorMode::Ansi16, _) => None,
            (ColorMode::Ansi256, Appearance::Dark) => Some(own("ansi:52")),
            (ColorMode::Ansi256, Appearance::Light) => Some(own("ansi:224")),
            (_, Appearance::Dark) => Some(own("#321b1d")),
            (_, Appearance::Light) => Some(own("#fceceb")),
        },
        tool_hover: match (mode, appearance) {
            (ColorMode::Ansi16, _) => None,
            (ColorMode::Ansi256, Appearance::Dark) => Some(own("ansi:234")),
            (ColorMode::Ansi256, Appearance::Light) => Some(own("ansi:255")),
            (_, Appearance::Dark) => Some(own("#1c1c1c")),
            (_, Appearance::Light) => Some(own("#f5f5f5")),
        },
        highlight: slot("ansi:6", LIGHT_RAMP.cyan),
        border: own("default"),
        surface: None,
        scroll_thumb: own(thumb),
        scroll_track: own(track),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one parameter per syntax class the palette colours"
)]
fn code(
    keyword: &str,
    string: &str,
    number: &str,
    comment: &str,
    func: &str,
    type_: &str,
    constant: &str,
    operator: &str,
    punctuation: &str,
) -> CodePalette {
    CodePalette {
        keyword: keyword.into(),
        string: string.into(),
        number: number.into(),
        comment: comment.into(),
        func: func.into(),
        type_: type_.into(),
        constant: constant.into(),
        operator: operator.into(),
        punctuation: punctuation.into(),
    }
}

pub fn terminal_code_palette(mode: ColorMode, appearance: Appearance) -> CodePalette {
    if light_ramp_applies(mode, appearance) {
        let r = &LIGHT_RAMP;
        return code(
            r.blue, r.green, r.yellow, r.muted, r.cyan, r.blue, r.yellow, "default", "default",
        );
    }
    code(
        "ansi:4", "ansi:2", "ansi:3", "ansi:8", "ansi:6", "ansi:4", "ansi:3", "default", "default",
    )
}
