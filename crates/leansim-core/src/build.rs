//! The settings file behind `leansim build`, and the checks on the command it wraps.
//! Setting names, value formats and the xcconfig grammar follow github.com/swiftlang/swift-build
//! (`CASOptions.swift`, `Swift.xcspec`, `Clang.xcspec`, `MacroConfigFileParser.swift`).

/// Every setting is limited to simulator SDKs, so a device build or archive never sees one.
const SIMULATOR: &str = "[sdk=*simulator*]";
const HEADER: &str =
    "// Written by `leansim build`. Do not edit: other builds may use this file.\n";

/// Which builds can use each other's Swift results. Swift's cache keys contain the paths of the
/// build folder, unless Xcode replaces them with fixed names.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SwiftSharing {
    /// Builds with the same source and build folder. Xcode 26 offers nothing more: its Swift driver
    /// puts some build folder paths into the key even with prefix mapping.
    SameBuildFolder,
    /// Any build folder. Source paths stay as they are, for the debugger.
    BuildFolders,
    /// Also any checkout. This replaces source paths too.
    Checkouts,
}

/// The first Xcode for which leansim turns on prefix mapping.
pub const PREFIX_MAPPING_XCODE: (u32, u32) = (27, 2);

#[derive(Clone, Copy)]
pub struct BuildSettings<'a> {
    pub cache_dir: &'a str,
    pub cache_limit_gb: u32,
    pub swift_sharing: SwiftSharing,
    pub test_build: bool,
}

impl BuildSettings<'_> {
    /// `include` is the caller's own settings file. It comes first, so these settings win.
    pub fn xcconfig(&self, include: Option<&str>) -> Result<String, String> {
        let mut text = HEADER.to_string();
        if let Some(path) = include {
            // The parser reads the name up to the next quote and knows no escapes.
            if path.contains('"') || path.contains(line_break) {
                return Err(format!(
                    "XCODE_XCCONFIG_FILE is {path:?}: a quote or line break in this path cannot be written in an xcconfig #include"
                ));
            }
            text += &format!("#include \"{path}\"\n");
        }
        let dir = self.cache_dir;
        if !dir.starts_with('/') {
            return Err(format!("cache folder {dir:?} must be an absolute path"));
        }
        if dir.contains("//")
            || dir.contains(['"', '\'', '\\', '$', ';'])
            || dir.contains(line_break)
            || dir.trim() != dir
        {
            return Err(format!(
                "cache folder {dir:?} cannot be written in an xcconfig file: use a path without quotes, `\\`, `$`, `;`, `//`, line breaks or spaces at the end"
            ));
        }
        let limit = format!("{}G", self.cache_limit_gb);
        let mut settings = vec![
            ("COMPILATION_CACHE_ENABLE_CACHING", "YES"),
            ("COMPILATION_CACHE_CAS_PATH", dir),
            ("COMPILATION_CACHE_LIMIT_SIZE", &limit),
        ];
        if self.swift_sharing != SwiftSharing::SameBuildFolder {
            settings.extend([
                ("SWIFT_ENABLE_PREFIX_MAPPING", "YES"),
                (
                    "SWIFT_OTHER_PREFIX_MAPPINGS",
                    r#"$(inherited) "$(OBJROOT)=/^objroot" "$(SYMROOT)=/^symroot""#,
                ),
            ]);
        }
        if self.swift_sharing == SwiftSharing::Checkouts {
            settings.extend([
                ("SWIFT_ENABLE_PROJECT_PREFIX_MAPPING", "YES"),
                ("CLANG_ENABLE_PREFIX_MAPPING", "YES"),
                ("CLANG_ENABLE_PROJECT_PREFIX_MAPPING", "YES"),
            ]);
        }
        if self.test_build {
            settings.extend([
                ("DEBUG_INFORMATION_FORMAT", "dwarf"),
                ("ONLY_ACTIVE_ARCH", "YES"),
                ("COMPILER_INDEX_STORE_ENABLE", "NO"),
            ]);
        }
        for (name, value) in settings {
            text += &format!("{name}{SIMULATOR} = {value}\n");
        }
        Ok(text)
    }
}

fn line_break(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// The caller's file that a generated file includes.
pub fn included_file(text: &str) -> Option<&str> {
    text.strip_prefix(HEADER)?
        .strip_prefix("#include \"")?
        .split_once('"')
        .map(|(path, _)| path)
}

/// Whether `leansim build` wrote this file and nobody changed it since.
pub fn is_generated(name: &str, text: &str) -> bool {
    text.starts_with(HEADER) && name == xcconfig_name(text)
}

/// A file name that depends only on the content (64-bit FNV-1a), so runs with different
/// options never replace each other's file.
pub fn xcconfig_name(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}.xcconfig")
}

/// Parses `20G`. Zero is refused because Xcode reads it as "no limit".
pub fn cache_limit(raw: &str) -> Result<u32, String> {
    raw.strip_suffix('G')
        .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| "use a whole number of gigabytes, such as 20G".into())
}

/// Whether the command runs `xcodebuild`, directly or through a tool such as `xcrun` or `env`,
/// with an `archive` action or `-exportArchive`. It cannot see inside scripts or shell strings.
pub fn is_archive(command: &[impl AsRef<str>]) -> bool {
    let mut args = command
        .iter()
        .map(AsRef::as_ref)
        .skip_while(|arg| arg.rsplit('/').next() != Some("xcodebuild"))
        .skip(1);
    while let Some(arg) = args.next() {
        match arg {
            "archive" | "-exportArchive" => return true,
            // These take a value, which may be a scheme or folder that is called "archive".
            "-project" | "-workspace" | "-scheme" | "-target" | "-configuration" | "-testPlan"
            | "-xcconfig" | "-derivedDataPath" | "-resultBundlePath" | "-archivePath" => {
                args.next();
            }
            _ => {}
        }
    }
    false
}

/// Whether an Xcode version such as `27.2` or `27.2.1` is at least `major.minor`.
pub fn xcode_at_least(version: &str, minimum: (u32, u32)) -> bool {
    let mut parts = version.split('.').map(|part| part.parse().ok());
    let major = parts.next().flatten();
    let minor = parts.next().unwrap_or(Some(0));
    major.zip(minor).is_some_and(|version| version >= minimum)
}

/// Quotes a value for `eval` in a POSIX shell.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: BuildSettings = BuildSettings {
        cache_dir: "/Users/a b/cache",
        cache_limit_gb: 20,
        swift_sharing: SwiftSharing::SameBuildFolder,
        test_build: false,
    };

    fn assignments(text: &str) -> Vec<&str> {
        text.lines().filter(|l| !l.starts_with("//")).collect()
    }

    #[test]
    fn default_settings_share_one_bounded_cache() {
        assert_eq!(
            assignments(&BASE.xcconfig(None).unwrap()),
            [
                "COMPILATION_CACHE_ENABLE_CACHING[sdk=*simulator*] = YES",
                "COMPILATION_CACHE_CAS_PATH[sdk=*simulator*] = /Users/a b/cache",
                "COMPILATION_CACHE_LIMIT_SIZE[sdk=*simulator*] = 20G",
            ]
        );
    }

    #[test]
    fn options_add_only_their_settings_and_never_leave_the_simulator() {
        let all = BuildSettings {
            swift_sharing: SwiftSharing::Checkouts,
            test_build: true,
            ..BASE
        }
        .xcconfig(None)
        .unwrap();
        let lines = assignments(&all);
        assert!(
            lines
                .iter()
                .all(|line| line.contains("[sdk=*simulator*] = "))
        );
        assert_eq!(
            lines[3..],
            [
                "SWIFT_ENABLE_PREFIX_MAPPING[sdk=*simulator*] = YES",
                r#"SWIFT_OTHER_PREFIX_MAPPINGS[sdk=*simulator*] = $(inherited) "$(OBJROOT)=/^objroot" "$(SYMROOT)=/^symroot""#,
                "SWIFT_ENABLE_PROJECT_PREFIX_MAPPING[sdk=*simulator*] = YES",
                "CLANG_ENABLE_PREFIX_MAPPING[sdk=*simulator*] = YES",
                "CLANG_ENABLE_PROJECT_PREFIX_MAPPING[sdk=*simulator*] = YES",
                "DEBUG_INFORMATION_FORMAT[sdk=*simulator*] = dwarf",
                "ONLY_ACTIVE_ARCH[sdk=*simulator*] = YES",
                "COMPILER_INDEX_STORE_ENABLE[sdk=*simulator*] = NO",
            ]
        );
        assert!(!all.contains("CODE_SIGNING"));
    }

    #[test]
    fn sharing_between_build_folders_leaves_source_paths_alone() {
        let text = BuildSettings {
            swift_sharing: SwiftSharing::BuildFolders,
            ..BASE
        }
        .xcconfig(None)
        .unwrap();
        assert!(text.contains("SWIFT_ENABLE_PREFIX_MAPPING[sdk=*simulator*] = YES\n"));
        assert!(text.contains("$(OBJROOT)=") && text.contains("$(SYMROOT)="));
        assert!(!text.contains("PROJECT_PREFIX_MAPPING") && !text.contains("CLANG_"));
    }

    #[test]
    fn only_unchanged_generated_files_are_recognised() {
        let text = BASE.xcconfig(None).unwrap();
        let name = xcconfig_name(&text);
        assert!(is_generated(&name, &text));
        assert!(!is_generated("own.xcconfig", &text));
        assert!(!is_generated(&name, &format!("{text}A = B\n")));
        assert!(!is_generated(&xcconfig_name("A = B\n"), "A = B\n"));
    }

    #[test]
    fn callers_file_comes_first_and_can_be_found_again() {
        // `//` starts a comment in a value but not between quotes.
        let path = "/Users/it's a//b/own.xcconfig";
        let text = BASE.xcconfig(Some(path)).unwrap();
        assert_eq!(
            assignments(&text)[0],
            "#include \"/Users/it's a//b/own.xcconfig\""
        );
        assert_eq!(included_file(&text), Some(path));
        assert_eq!(included_file(&BASE.xcconfig(None).unwrap()), None);
        assert_eq!(included_file("#include \"/other.xcconfig\"\n"), None);
        for bad in ["/a\"b", "/a\nb", "/a\rb", "/a\u{2028}b"] {
            assert!(BASE.xcconfig(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn cache_folder_that_xcconfig_would_misread_is_refused() {
        for bad in [
            "relative",
            "",
            "/a//b",
            "/a\"b",
            "/a'b",
            "/a\\",
            "/a$(HOME)",
            "/a;",
            "/a\nB = C",
            "/a\u{2029}b",
            "/a ",
        ] {
            let settings = BuildSettings {
                cache_dir: bad,
                ..BASE
            };
            assert!(settings.xcconfig(None).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn file_name_follows_the_content() {
        let one = BASE.xcconfig(None).unwrap();
        let two = BuildSettings {
            cache_limit_gb: 21,
            ..BASE
        }
        .xcconfig(None)
        .unwrap();
        assert_eq!(xcconfig_name(&one), xcconfig_name(&one));
        assert_ne!(xcconfig_name(&one), xcconfig_name(&two));
    }

    #[test]
    fn cache_limits() {
        assert_eq!(cache_limit("20G"), Ok(20));
        for bad in [
            "",
            "G",
            "0G",
            "20",
            "20g",
            "20M",
            "-1G",
            "+1G",
            "1.5G",
            "99999999999G",
        ] {
            assert!(cache_limit(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn archives_are_recognised_only_as_xcodebuild_actions() {
        let archive = |line: &str| is_archive(&line.split(' ').collect::<Vec<_>>());
        for line in [
            "xcodebuild archive",
            "xcodebuild -scheme App -quiet archive",
            "/usr/bin/xcodebuild -exportArchive -archivePath a",
            "env A=1 xcrun xcodebuild -scheme archive clean archive",
        ] {
            assert!(archive(line), "{line}");
        }
        for line in [
            "xcodebuild -scheme archive build",
            "xcodebuild -archivePath archive test",
            "tar archive",
            "npx detox build -c ios.release",
        ] {
            assert!(!archive(line), "{line}");
        }
    }

    #[test]
    fn xcode_versions_compare_as_numbers() {
        for new in ["27.2", "27.2.1", "27.10", "28", "28.0"] {
            assert!(xcode_at_least(new, (27, 2)), "{new}");
        }
        for old in ["27.1.9", "27", "26.5", "", "x", "27.x"] {
            assert!(!xcode_at_least(old, (27, 2)), "{old}");
        }
    }

    #[test]
    fn shell_values_survive_quotes_and_expansion() {
        assert_eq!(shell_quote("/a b/$HOME"), "'/a b/$HOME'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }
}
