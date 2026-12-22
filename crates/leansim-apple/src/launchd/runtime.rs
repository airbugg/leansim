use super::Session;
use crate::measure::dyld::{first_root, missing_from_listing};
use std::path::PathBuf;

impl Session<'_> {
    fn list_runtimes(&self) -> Result<Vec<u8>, crate::Error> {
        self.runner.run(
            self.device.set_token(),
            &["list", "runtimes", "-j"],
            self.limit(self.timeouts.spawn),
        )
    }

    // launchd uses the first matching root, even without a build or availability flag.
    pub(super) fn runtime_root(&self) -> Option<PathBuf> {
        let id = &self.device.runtime_id;
        if id.is_empty() {
            return None;
        }
        self.runtime_hint
            .get()
            .cloned()
            .or_else(|| first_root(&self.list_runtimes().ok()?, id))
    }

    pub fn missing_dyld_cache(&self) -> bool {
        self.list_runtimes()
            .and_then(|out| {
                // on --no-reboot uses the same runtime for its batch of jobs.
                let id = &self.device.runtime_id;
                if let Some(root) = first_root(&out, id) {
                    let _ = self.runtime_hint.set(root);
                }
                missing_from_listing(&out, id)
            })
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_writes::fixtures::Temp;
    #[test]
    fn first_root_includes_unavailable_images() {
        let temp = Temp::new();
        let data=serde_json::to_vec(&serde_json::json!({"runtimes":[
            {"identifier":"other","runtimeRoot":"/other"},
            {"identifier":"runtime","runtimeRoot":"/stale","buildversion":"123","isAvailable":false},
            {"identifier":"runtime","runtimeRoot":temp.0,"buildversion":"456","isAvailable":true}
        ]})).unwrap();
        assert_eq!(first_root(&data, "runtime"), Some("/stale".into()));
        assert_eq!(first_root(&data, "unknown"), None);
    }
}
