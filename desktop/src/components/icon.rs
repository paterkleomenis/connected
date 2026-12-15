use gpui::{Hsla, IntoElement, SharedString, Styled, px, svg};

macro_rules! define_icons {
    ($(
        $(#[$meta:meta])*
        $variant:ident => $file:literal,
    )*) => {
        /// All icons shipped with the app. Paths point at embedded SVG assets.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum IconName {
            $(
                $(#[$meta])*
                $variant,
            )*
        }

        impl IconName {
            pub const ALL: &[IconName] = &[
                $(IconName::$variant,)*
            ];

            pub fn from_path(path: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|icon| icon.path() == path)
            }

            pub fn path(self) -> &'static str {
                match self {
                    $(IconName::$variant => concat!("icons/", $file),)*
                }
            }

            pub fn bytes(self) -> &'static [u8] {
                match self {
                    $(IconName::$variant => {
                        include_bytes!(concat!("../../assets/icons/", $file))
                    })*
                }
            }
        }
    };
}

define_icons! {
    Android => "android.svg",
    Ios => "ios.svg",
    Linux => "linux.svg",
    Windows => "windows.svg",
    Macos => "macos.svg",
    //Pending icon setting feature
    #[allow(dead_code)]
    Tablet => "tablet.svg",
    Desktop => "desktop.svg",
    //Pending icon setting feature
    #[allow(dead_code)]
    Laptop => "laptop.svg",
    //Pending icon setting feature
    #[allow(dead_code)]
    Tv => "tv.svg",
    //Pending icon setting feature
    #[allow(dead_code)]
    Watch => "watch.svg",
    DeviceUnknown => "device-unknown.svg",
    NavDevices => "nav-devices.svg",
    NavSettings => "nav-settings.svg",
    NavClipboard => "nav-clipboard.svg",
    NavTransfers => "nav-transfers.svg",
    NavFiles => "nav-files.svg",
    NavMedia => "nav-media.svg",
    NavPhone => "nav-phone.svg",
    File => "file.svg",
    Folder => "folder.svg",
    Send => "send.svg",
    Download => "download.svg",
    Upload => "upload.svg",
    Sync => "sync.svg",
    Refresh => "refresh.svg",
    Pair => "pair.svg",
    Unpair => "unpair.svg",
    Back => "back.svg",
    Close => "close.svg",
    Check => "check.svg",
    Warning => "warning.svg",
    Error => "error.svg",
    ArrowRight => "arrow-right.svg",
    Paste => "paste.svg",
    Play => "play.svg",
    Pause => "pause.svg",
    Next => "next.svg",
    Previous => "previous.svg",
    VolumeUp => "volume-up.svg",
    VolumeDown => "volume-down.svg",
    Music => "music.svg",
    Call => "call.svg",
    Message => "message.svg",
    Contact => "contact.svg",
    Power => "power.svg",
    Untrusted => "untrusted.svg",
    Searching => "searching.svg",
    Star => "star.svg",
    Bell => "bell.svg",
    Logo => "logo.svg",
}

pub fn icon(name: IconName, size: f32, color: impl Into<Hsla>) -> impl IntoElement {
    svg()
        .path(SharedString::from(name.path()))
        .flex_none()
        .size(px(size))
        .text_color(color.into())
}
