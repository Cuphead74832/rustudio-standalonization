//! Web stub for `standalone_ui.rs`: export/offline-project/local-team
//! features need a filesystem and sockets, so on wasm they explain
//! themselves instead. Same public surface as the native module.

use std::path::PathBuf;

use crate::app::Editor;

/// Web stub: no filesystem/keytool in the browser, nothing to do.
pub fn ensure_signing_keys_on_startup() {}

pub struct OfflineProjectStub {
    pub root: PathBuf,
    pub places: Vec<PathBuf>,
    pub main_place_id: Option<u64>,
}

#[derive(Default)]
pub struct StandaloneUi {
    pub asset_open: bool,
    pub export_open: bool,
    pub local_open: bool,
    pub offline: Option<OfflineProjectStub>,
}

impl Editor {
    fn standalone_unavailable(&mut self) {
        self.warn("Standalone export / offline projects are only available in the desktop app");
    }
    pub fn standalone_open_asset_server(&mut self) {
        self.standalone_unavailable();
    }
    pub fn standalone_open_export(&mut self) {
        self.standalone_unavailable();
    }
    pub fn standalone_save_as_offline_project(&mut self) {
        self.standalone_unavailable();
    }
    pub fn standalone_offline_folder_picked(&mut self, _root: PathBuf) {}
    pub fn standalone_export_path_picked(
        &mut self,
        _purpose: &crate::file_dialog::Purpose,
        _path: PathBuf,
    ) {
    }
    pub fn standalone_try_open_offline_folder(&mut self, _dir: &std::path::Path) -> bool {
        false
    }
    pub fn standalone_set_current_as_main_scene(&mut self) {
        self.standalone_unavailable();
    }
    pub fn standalone_windows(&mut self, _ctx: &egui::Context) {}
    pub fn project_tree_panel_ui(&mut self, ui: &mut egui::Ui) {
        ui.label("Project Tree is only available in the desktop app.");
    }
}
