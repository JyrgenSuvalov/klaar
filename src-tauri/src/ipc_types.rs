//! TypeScript declarations for the types that cross IPC, generated with
//! ts-rs into `src/generated/ipc/`, one file per type. The frontend imports
//! them instead of mirroring the Rust types by hand.
//!
//! The files are checked in; `ipc_types_are_current` fails when they no
//! longer match the Rust types. Regenerate them with
//! `KLAAR_WRITE_IPC_TYPES=1 cargo test ipc_types`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ts_rs::{Config, TypeVisitor, TS};

/// Every type here is written along with the types it refers to.
fn visit_roots(v: &mut Collect) {
    use crate::commands::driver::InstallError;
    use crate::commands::mute::MuteChangedPayload;
    use crate::commands::system::{FrontendErrorPayload, OnboardingPersistedState, RebootError};
    use crate::commands::{EqBandUpdate, RestoreSessionResult, SpectrumData};
    use crate::device_manager::AudioDevice;
    use crate::engine_error::EngineError;
    use crate::engine_state::MeterData;
    use crate::profile_manager::{AllDspParams, ProfileSummary};
    use crate::settings_manager::AppSettings;
    use crate::update_check::UpdateStatus;

    v.visit::<AllDspParams>();
    v.visit::<ProfileSummary>();
    v.visit::<RestoreSessionResult>();
    v.visit::<AppSettings>();
    v.visit::<EqBandUpdate>();
    v.visit::<SpectrumData>();
    v.visit::<MeterData>();
    v.visit::<AudioDevice>();
    v.visit::<EngineError>();
    v.visit::<MuteChangedPayload>();
    v.visit::<UpdateStatus>();
    v.visit::<OnboardingPersistedState>();
    v.visit::<InstallError>();
    v.visit::<RebootError>();
    v.visit::<FrontendErrorPayload>();
}

/// Each type's file contents, keyed by file name.
struct Collect {
    cfg: Config,
    files: BTreeMap<PathBuf, String>,
}

impl TypeVisitor for Collect {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        let Some(path) = T::output_path() else { return };
        if self.files.contains_key(&path) {
            return;
        }
        let contents = T::export_to_string(&self.cfg).expect("type exports");
        self.files.insert(path, contents);
        T::visit_dependencies(self);
    }
}

fn generated() -> BTreeMap<PathBuf, String> {
    let mut v = Collect {
        cfg: Config::new(),
        files: BTreeMap::new(),
    };
    visit_roots(&mut v);
    v.files
}

fn checked_in(dir: &Path) -> BTreeMap<PathBuf, String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return BTreeMap::new();
    };
    entries
        .map(|e| e.expect("readable entry").path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "ts"))
        .map(|p| {
            let contents = std::fs::read_to_string(&p).expect("readable file");
            (PathBuf::from(p.file_name().expect("has a name")), contents)
        })
        .collect()
}

#[test]
fn ipc_types_are_current() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/generated/ipc");
    let expected = generated();

    if std::env::var_os("KLAAR_WRITE_IPC_TYPES").is_some() {
        std::fs::create_dir_all(&dir).expect("create dir");
        for stale in checked_in(&dir)
            .keys()
            .filter(|p| !expected.contains_key(*p))
        {
            std::fs::remove_file(dir.join(stale)).expect("remove stale file");
        }
        for (path, contents) in &expected {
            std::fs::write(dir.join(path), contents).expect("write file");
        }
        return;
    }

    let actual = checked_in(&dir);
    let names = |m: &BTreeMap<PathBuf, String>| m.keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        names(&actual),
        names(&expected),
        "src/generated/ipc/ has a different set of files; \
         regenerate with `KLAAR_WRITE_IPC_TYPES=1 cargo test ipc_types`"
    );
    for (path, contents) in &expected {
        assert_eq!(
            &actual[path],
            contents,
            "src/generated/ipc/{} is stale; \
             regenerate with `KLAAR_WRITE_IPC_TYPES=1 cargo test ipc_types`",
            path.display()
        );
    }
}
