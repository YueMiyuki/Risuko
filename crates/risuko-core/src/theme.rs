#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LightColorScheme {
    #[default]
    Default,
    CatppuccinLatte,
    TokyoNightDay,
    NordLight,
    GruvboxLight,
    RosePineDawn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DarkColorScheme {
    #[default]
    Default,
    CatppuccinMocha,
    CatppuccinMacchiato,
    CatppuccinFrappe,
    TokyoNightStorm,
    Nord,
    GruvboxDark,
    RosePine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveColorScheme {
    Light(LightColorScheme),
    Dark(DarkColorScheme),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteSeed {
    pub is_dark: bool,
    pub bg: u32,
    pub surface_1: u32,
    pub surface_2: u32,
    pub card: u32,
    pub popover: u32,
    pub border_rgba: u32,
    pub border_strong_rgba: u32,
    pub text_1: u32,
    pub text_2: u32,
    pub text_3: u32,
    pub primary: u32,
    pub on_accent: u32,
    pub danger_fg: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
    pub seeding: u32,
    pub scheduled: u32,
    pub chart_download: u32,
    pub chart_upload: u32,
}

impl LightColorScheme {
    pub const ALL: [Self; 6] = [
        Self::Default,
        Self::CatppuccinLatte,
        Self::TokyoNightDay,
        Self::NordLight,
        Self::GruvboxLight,
        Self::RosePineDawn,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::CatppuccinLatte => "catppuccin-latte",
            Self::TokyoNightDay => "tokyo-night-day",
            Self::NordLight => "nord-light",
            Self::GruvboxLight => "gruvbox-light",
            Self::RosePineDawn => "rose-pine-dawn",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "catppuccin" | "catppuccin-latte" => Self::CatppuccinLatte,
            "tokyo-night" | "tokyo-night-day" => Self::TokyoNightDay,
            "nord" | "nord-light" => Self::NordLight,
            "gruvbox" | "gruvbox-light" => Self::GruvboxLight,
            "rose-pine" | "rose-pine-dawn" => Self::RosePineDawn,
            _ => Self::Default,
        }
    }

    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::CatppuccinLatte => Some("Catppuccin Latte"),
            Self::TokyoNightDay => Some("Tokyo Night Day"),
            Self::NordLight => Some("Nord Light"),
            Self::GruvboxLight => Some("Gruvbox Light"),
            Self::RosePineDawn => Some("Rosé Pine Dawn"),
        }
    }

    pub fn seed(self) -> PaletteSeed {
        match self {
            Self::Default => DEFAULT_LIGHT,
            Self::CatppuccinLatte => CATPPUCCIN_LATTE,
            Self::TokyoNightDay => TOKYO_NIGHT_DAY,
            Self::NordLight => NORD_LIGHT,
            Self::GruvboxLight => GRUVBOX_LIGHT,
            Self::RosePineDawn => ROSE_PINE_DAWN,
        }
    }
}

impl DarkColorScheme {
    pub const ALL: [Self; 8] = [
        Self::Default,
        Self::CatppuccinMocha,
        Self::CatppuccinMacchiato,
        Self::CatppuccinFrappe,
        Self::TokyoNightStorm,
        Self::Nord,
        Self::GruvboxDark,
        Self::RosePine,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::CatppuccinMacchiato => "catppuccin-macchiato",
            Self::CatppuccinFrappe => "catppuccin-frappe",
            Self::TokyoNightStorm => "tokyo-night-storm",
            Self::Nord => "nord",
            Self::GruvboxDark => "gruvbox-dark",
            Self::RosePine => "rose-pine",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "catppuccin" | "catppuccin-mocha" => Self::CatppuccinMocha,
            "catppuccin-macchiato" => Self::CatppuccinMacchiato,
            "catppuccin-frappe" => Self::CatppuccinFrappe,
            "tokyo-night" | "tokyo-night-storm" => Self::TokyoNightStorm,
            "nord" => Self::Nord,
            "gruvbox" | "gruvbox-dark" => Self::GruvboxDark,
            "rose-pine" => Self::RosePine,
            _ => Self::Default,
        }
    }

    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::CatppuccinMocha => Some("Catppuccin Mocha"),
            Self::CatppuccinMacchiato => Some("Catppuccin Macchiato"),
            Self::CatppuccinFrappe => Some("Catppuccin Frappé"),
            Self::TokyoNightStorm => Some("Tokyo Night Storm"),
            Self::Nord => Some("Nord"),
            Self::GruvboxDark => Some("Gruvbox Dark"),
            Self::RosePine => Some("Rosé Pine"),
        }
    }

    pub fn seed(self) -> PaletteSeed {
        match self {
            Self::Default => DEFAULT_DARK,
            Self::CatppuccinMocha => CATPPUCCIN_MOCHA,
            Self::CatppuccinMacchiato => CATPPUCCIN_MACCHIATO,
            Self::CatppuccinFrappe => CATPPUCCIN_FRAPPE,
            Self::TokyoNightStorm => TOKYO_NIGHT_STORM,
            Self::Nord => NORD_DARK,
            Self::GruvboxDark => GRUVBOX_DARK,
            Self::RosePine => ROSE_PINE_MAIN,
        }
    }
}

impl ActiveColorScheme {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark(_))
    }

    pub fn is_default(self) -> bool {
        matches!(
            self,
            Self::Light(LightColorScheme::Default) | Self::Dark(DarkColorScheme::Default)
        )
    }

    pub fn seed(self) -> PaletteSeed {
        match self {
            Self::Light(scheme) => scheme.seed(),
            Self::Dark(scheme) => scheme.seed(),
        }
    }
}

const DEFAULT_LIGHT: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xffffff,
    surface_1: 0xf8f8f9,
    surface_2: 0xf0f0f2,
    card: 0xffffff,
    popover: 0xffffff,
    border_rgba: 0x00000012,
    border_strong_rgba: 0x00000024,
    text_1: 0x17181a,
    text_2: 0x5c5f66,
    text_3: 0x9498a1,
    primary: 0x619eff,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x22c55e,
    warning: 0xf59e0b,
    danger: 0xef4444,
    seeding: 0xa78bfa,
    scheduled: 0x38bdf8,
    chart_download: 0x14b8a6,
    chart_upload: 0xfb923c,
};

const DEFAULT_DARK: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x111111,
    surface_1: 0x161616,
    surface_2: 0x1e1e1e,
    card: 0x161616,
    popover: 0x1e1e1e,
    border_rgba: 0xffffff14,
    border_strong_rgba: 0xffffff29,
    text_1: 0xececec,
    text_2: 0xa3a3a3,
    text_3: 0x6f6f6f,
    primary: 0x619eff,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x22c55e,
    warning: 0xf59e0b,
    danger: 0xef4444,
    seeding: 0xa78bfa,
    scheduled: 0x38bdf8,
    chart_download: 0x14b8a6,
    chart_upload: 0xfb923c,
};

const CATPPUCCIN_LATTE: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xeff1f5,
    surface_1: 0xe6e9ef,
    surface_2: 0xccd0da,
    card: 0xeff1f5,
    popover: 0xeff1f5,
    border_rgba: 0xccd0daff,
    border_strong_rgba: 0xbcc0ccff,
    text_1: 0x4c4f69,
    text_2: 0x5c5f77,
    text_3: 0x8c8fa1,
    primary: 0x1e66f5,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x40a02b,
    warning: 0xdf8e1d,
    danger: 0xd20f39,
    seeding: 0x8839ef,
    scheduled: 0x04a5e5,
    chart_download: 0x179299,
    chart_upload: 0xfe640b,
};

const CATPPUCCIN_MOCHA: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x1e1e2e,
    surface_1: 0x181825,
    surface_2: 0x313244,
    card: 0x181825,
    popover: 0x313244,
    border_rgba: 0x313244ff,
    border_strong_rgba: 0x45475aff,
    text_1: 0xcdd6f4,
    text_2: 0xbac2de,
    text_3: 0x7f849c,
    primary: 0x89b4fa,
    on_accent: 0x11111b,
    danger_fg: 0x11111b,
    success: 0xa6e3a1,
    warning: 0xf9e2af,
    danger: 0xf38ba8,
    seeding: 0xcba6f7,
    scheduled: 0x89dceb,
    chart_download: 0x94e2d5,
    chart_upload: 0xfab387,
};

const CATPPUCCIN_MACCHIATO: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x24273a,
    surface_1: 0x1e2030,
    surface_2: 0x363a4f,
    card: 0x1e2030,
    popover: 0x363a4f,
    border_rgba: 0x363a4fff,
    border_strong_rgba: 0x494d64ff,
    text_1: 0xcad3f5,
    text_2: 0xb8c0e0,
    text_3: 0x8087a2,
    primary: 0x8aadf4,
    on_accent: 0x181926,
    danger_fg: 0x181926,
    success: 0xa6da95,
    warning: 0xeed49f,
    danger: 0xed8796,
    seeding: 0xc6a0f6,
    scheduled: 0x91d7e3,
    chart_download: 0x8bd5ca,
    chart_upload: 0xf5a97f,
};

const CATPPUCCIN_FRAPPE: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x303446,
    surface_1: 0x292c3c,
    surface_2: 0x414559,
    card: 0x292c3c,
    popover: 0x414559,
    border_rgba: 0x414559ff,
    border_strong_rgba: 0x51576dff,
    text_1: 0xc6d0f5,
    text_2: 0xb5bfe2,
    text_3: 0x838ba7,
    primary: 0x8caaee,
    on_accent: 0x232634,
    danger_fg: 0x232634,
    success: 0xa6d189,
    warning: 0xe5c890,
    danger: 0xe78284,
    seeding: 0xca9ee6,
    scheduled: 0x99d1db,
    chart_download: 0x81c8be,
    chart_upload: 0xef9f76,
};

const TOKYO_NIGHT_DAY: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xe1e2e7,
    surface_1: 0xd5d6db,
    surface_2: 0xc4c8da,
    card: 0xe9e9ed,
    popover: 0xe9e9ed,
    border_rgba: 0xc4c8daff,
    border_strong_rgba: 0x9aa5ceff,
    text_1: 0x343b58,
    text_2: 0x565a6e,
    text_3: 0x848cb5,
    primary: 0x34548a,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x587539,
    warning: 0x8c6c3e,
    danger: 0xc64343,
    seeding: 0x7847bd,
    scheduled: 0x007197,
    chart_download: 0x118c74,
    chart_upload: 0xb15c00,
};

const TOKYO_NIGHT_STORM: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x24283b,
    surface_1: 0x1f2335,
    surface_2: 0x292e42,
    card: 0x1f2335,
    popover: 0x292e42,
    border_rgba: 0x292e42ff,
    border_strong_rgba: 0x414868ff,
    text_1: 0xc0caf5,
    text_2: 0xa9b1d6,
    text_3: 0x565f89,
    primary: 0x7aa2f7,
    on_accent: 0x15161e,
    danger_fg: 0x15161e,
    success: 0x9ece6a,
    warning: 0xe0af68,
    danger: 0xf7768e,
    seeding: 0xbb9af7,
    scheduled: 0x7dcfff,
    chart_download: 0x1abc9c,
    chart_upload: 0xff9e64,
};

const NORD_LIGHT: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xeceff4,
    surface_1: 0xe5e9f0,
    surface_2: 0xd8dee9,
    card: 0xeceff4,
    popover: 0xeceff4,
    border_rgba: 0xd8dee9ff,
    border_strong_rgba: 0xc2cbd9ff,
    text_1: 0x2e3440,
    text_2: 0x434c5e,
    text_3: 0x4c566a,
    primary: 0x3b6ea5,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x62804a,
    warning: 0x9a7426,
    danger: 0xa9444e,
    seeding: 0x82597b,
    scheduled: 0x3b7a8c,
    chart_download: 0x4c7c7b,
    chart_upload: 0xb46246,
};

const NORD_DARK: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x2e3440,
    surface_1: 0x3b4252,
    surface_2: 0x434c5e,
    card: 0x3b4252,
    popover: 0x434c5e,
    border_rgba: 0x434c5eff,
    border_strong_rgba: 0x4c566aff,
    text_1: 0xeceff4,
    text_2: 0xd8dee9,
    text_3: 0x7b88a1,
    primary: 0x88c0d0,
    on_accent: 0x2e3440,
    danger_fg: 0x2e3440,
    success: 0xa3be8c,
    warning: 0xebcb8b,
    danger: 0xe2858e,
    seeding: 0xb48ead,
    scheduled: 0x81a1c1,
    chart_download: 0x8fbcbb,
    chart_upload: 0xd08770,
};

const GRUVBOX_LIGHT: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xfbf1c7,
    surface_1: 0xf2e5bc,
    surface_2: 0xebdbb2,
    card: 0xfbf1c7,
    popover: 0xfbf1c7,
    border_rgba: 0xd5c4a1ff,
    border_strong_rgba: 0xbdae93ff,
    text_1: 0x282828,
    text_2: 0x504945,
    text_3: 0x7c6f64,
    primary: 0x076678,
    on_accent: 0xfbf1c7,
    danger_fg: 0xfbf1c7,
    success: 0x79740e,
    warning: 0xb57614,
    danger: 0x9d0006,
    seeding: 0x8f3f71,
    scheduled: 0x427b58,
    chart_download: 0x427b58,
    chart_upload: 0xaf3a03,
};

const GRUVBOX_DARK: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x282828,
    surface_1: 0x1d2021,
    surface_2: 0x3c3836,
    card: 0x1d2021,
    popover: 0x3c3836,
    border_rgba: 0x3c3836ff,
    border_strong_rgba: 0x504945ff,
    text_1: 0xebdbb2,
    text_2: 0xd5c4a1,
    text_3: 0x928374,
    primary: 0x83a598,
    on_accent: 0x1d2021,
    danger_fg: 0x1d2021,
    success: 0xb8bb26,
    warning: 0xfabd2f,
    danger: 0xfb4934,
    seeding: 0xd3869b,
    scheduled: 0x8ec07c,
    chart_download: 0x8ec07c,
    chart_upload: 0xfe8019,
};

const ROSE_PINE_DAWN: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xfaf4ed,
    surface_1: 0xf2e9e1,
    surface_2: 0xdfdad9,
    card: 0xfffaf3,
    popover: 0xfffaf3,
    border_rgba: 0xdfdad9ff,
    border_strong_rgba: 0xcecacdff,
    text_1: 0x575279,
    text_2: 0x686382,
    text_3: 0x9893a5,
    primary: 0x286983,
    on_accent: 0xfaf4ed,
    danger_fg: 0xfaf4ed,
    success: 0x56949f,
    warning: 0xea9d34,
    danger: 0xa64965,
    seeding: 0x907aa9,
    scheduled: 0x56949f,
    chart_download: 0x56949f,
    chart_upload: 0xd7827e,
};

const ROSE_PINE_MAIN: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x191724,
    surface_1: 0x1f1d2e,
    surface_2: 0x26233a,
    card: 0x1f1d2e,
    popover: 0x26233a,
    border_rgba: 0x26233aff,
    border_strong_rgba: 0x403d52ff,
    text_1: 0xe0def4,
    text_2: 0x908caa,
    text_3: 0x6e6a86,
    primary: 0xebbcba,
    on_accent: 0x191724,
    danger_fg: 0x191724,
    success: 0x9ccfd8,
    warning: 0xf6c177,
    danger: 0xeb6f92,
    seeding: 0xc4a7e7,
    scheduled: 0x31748f,
    chart_download: 0x9ccfd8,
    chart_upload: 0xf6c177,
};
