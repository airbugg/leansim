// Package names from avdslim by Krunal Bhalala, MIT license (see NOTICE).
// https://github.com/kdbhalala/avdslim/blob/main/internal/bloat/packages.go
use serde::Serialize;

const AGGRESSIVE_WARNING: &str = "Disables Chrome and the Play Store. Custom Tabs, \
                                  browser intents and Play-backed GMS APIs stop working.";

#[derive(Serialize)]
pub struct Category {
    pub name: &'static str,
    pub packages: &'static [&'static str],
    pub default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<&'static str>,
}

pub const CATEGORIES: &[Category] = &[
    Category {
        name: "assistant",
        default: true,
        warning: None,
        packages: &[
            "com.google.android.googlequicksearchbox",
            "com.google.android.as",
            "com.google.android.as.oss",
        ],
    },
    Category {
        name: "ai-wellbeing",
        default: true,
        warning: None,
        packages: &[
            "com.google.android.apps.wellbeing",
            "com.google.android.settings.intelligence",
            "com.google.android.apps.bard",
            "com.google.android.apps.restore",
            "com.google.android.apps.pulse",
            "com.google.android.configupdater",
            "com.google.android.projection.gearhead",
            "com.android.imsserviceentitlement",
            "com.android.carrierdefaultapp",
            "com.google.android.ondevicepersonalization.services",
            "com.google.android.federatedcompute",
            "com.google.android.glasses.companion",
            "com.google.android.glasses.core",
            "com.google.android.apps.safetyhub",
            "com.google.android.markup",
        ],
    },
    Category {
        name: "media-apps",
        default: true,
        warning: None,
        packages: &[
            "com.google.android.apps.photos",
            "com.google.android.youtube",
            "com.google.android.videos",
            "com.google.android.music",
            "com.google.android.apps.youtube.music",
            "com.google.android.apps.maps",
            "com.google.android.gm",
            "com.google.android.apps.docs",
            "com.android.gallery3d",
            "com.android.music",
            "com.android.camera2",
            "com.android.cameraextensions",
            "com.android.DeviceAsWebcam",
            "com.android.bluetoothmidiservice",
        ],
    },
    Category {
        name: "telephony",
        default: true,
        warning: None,
        packages: &[
            "com.google.android.apps.messaging",
            "com.google.android.dialer",
            "com.google.android.contacts",
            "com.android.mms",
            "com.android.dialer",
            "com.android.contacts",
            "com.google.android.cellbroadcastservice",
            "com.android.cellbroadcastreceiver",
            "com.google.android.telephony.satellite",
            "com.android.stk",
        ],
    },
    Category {
        name: "accessibility-speech",
        default: true,
        warning: None,
        packages: &[
            "com.google.android.tts",
            "com.google.android.marvin.talkback",
            "com.google.android.apps.accessibility.voiceaccess",
        ],
    },
    Category {
        name: "printing",
        default: true,
        warning: None,
        packages: &[
            "com.android.printspooler",
            "com.android.bips",
            "com.google.android.printservice.recommendation",
        ],
    },
    Category {
        name: "telemetry-screensavers",
        default: true,
        warning: None,
        packages: &[
            "com.google.android.feedback",
            "com.android.traceur",
            "com.android.dreams.basic",
            "com.android.dreams.phototable",
            "com.android.wallpaper.livepicker",
            "com.google.android.apps.wallpaper",
            "com.android.emergency",
            "com.android.calendar",
            "com.google.android.calendar",
            "com.android.deskclock",
            "com.google.android.deskclock",
            "com.android.calculator2",
            "com.google.android.calculator",
        ],
    },
    Category {
        name: "ads-sandbox",
        default: true,
        warning: None,
        packages: &[
            "com.google.android.adservices.api",
            "com.google.mainline.adservices",
        ],
    },
    Category {
        name: "aggressive",
        default: false,
        warning: Some(AGGRESSIVE_WARNING),
        packages: &[
            "com.android.vending",
            "com.android.chrome",
            "com.android.emulator.multidisplay",
            "com.google.android.healthconnect.controller",
        ],
    },
];

fn protected(name: &str) -> bool {
    name.starts_with("com.android.providers.")
        || name.starts_with("com.google.android.inputmethod.")
        || name.starts_with("com.google.android.trichromelibrary")
        || name.starts_with("com.google.android.webview")
        || name.starts_with("com.google.android.providers.")
        || name.starts_with("com.android.networkstack")
        || name.starts_with("com.google.android.networkstack")
        || matches!(
            name,
            "android"
                | "com.android.systemui"
                | "com.android.launcher"
                | "com.android.launcher2"
                | "com.android.launcher3"
                | "com.google.android.apps.nexuslauncher"
                | "com.android.phone"
                | "com.google.android.gms"
                | "com.google.android.gsf"
                | "com.android.webview"
                | "com.android.inputmethod.latin"
                | "com.android.shell"
                | "com.android.settings"
                | "com.google.android.bluetooth"
                | "com.android.bluetooth"
                | "com.android.packageinstaller"
                | "com.google.android.packageinstaller"
                | "com.android.permissioncontroller"
                | "com.google.android.permissioncontroller"
                | "com.android.sdksandbox"
                | "com.google.android.sdksandbox"
                | "com.android.connectivity.resources"
                | "com.google.android.connectivity.resources"
                | "com.android.wifi.resources"
                | "com.google.android.wifi.resources"
                | "com.android.ext.services"
                | "com.google.android.ext.services"
                | "com.android.ext.shared"
                | "com.google.android.ext.shared"
                | "com.android.modulemetadata"
                | "com.google.android.modulemetadata"
                | "com.android.server.telecom"
                | "com.android.location.fused"
                | "com.android.inputdevices"
                | "com.android.intentresolver"
                | "com.android.externalstorage"
                | "com.android.documentsui"
                | "com.google.android.documentsui"
                | "com.android.photopicker"
                | "com.google.android.photopicker"
                | "com.android.keychain"
                | "com.android.certinstaller"
                | "com.android.proxyhandler"
                | "com.android.localtransport"
                | "com.android.fallback"
        )
}

fn identifier(name: &str) -> bool {
    name.split('.').all(|part| {
        let mut bytes = part.bytes();
        bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
            && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

pub(super) fn checked(categories: &[Category], name: &str) -> Option<&'static str> {
    if !name.contains('.') || !identifier(name) || protected(name) {
        return None;
    }
    categories
        .iter()
        .flat_map(|c| c.packages.iter().copied())
        .find(|&pkg| pkg == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_invariants() {
        let mut seen = HashSet::new();
        for c in CATEGORIES {
            assert_eq!(c.default, c.name != "aggressive");
            for &name in c.packages {
                assert!(seen.insert(name), "duplicate {name}");
                assert_eq!(checked(CATEGORIES, name), Some(name));
                assert!(!name.ends_with("setupwizard") && !name.ends_with("partnersetup"));
            }
        }
        assert_eq!(seen.len(), 67);
        let aggressive = CATEGORIES.iter().find(|c| !c.default).unwrap();
        assert_eq!(
            aggressive.packages,
            [
                "com.android.vending",
                "com.android.chrome",
                "com.android.emulator.multidisplay",
                "com.google.android.healthconnect.controller",
            ]
        );
        let notice = include_str!("../../../../NOTICE");
        assert!(notice.contains("avdslim"));
        assert!(notice.contains("Copyright (c) 2026 Krunal Bhalala"));
        let source = include_str!("catalog.rs");
        assert!(source.starts_with("// Package names from avdslim"));
    }
}
