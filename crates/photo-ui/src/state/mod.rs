//! 状态模块导出

pub mod app_state;
pub mod import_session;
pub mod quick_identify_session;
mod browse;
pub mod engine_ops;
pub mod clipboard_file;
pub mod folder_picker;
pub mod review_ops;

pub use crate::model::atlas::AtlasSortMode;
pub use app_state::{
    ActiveDialog, AppState, CopyDraft, CopyOutcome, CopyScope, SettingsTab, ViewMode,
};
pub use engine_ops::{
    CopyPreviewCounts, cancel_copy, copy_dest_error, copy_outcome_counts, copy_preview_counts,
    copy_preview_state_fingerprint, copy_results_from_report, copy_source_paths,
    copy_source_paths_from, copy_summary, defer_entity_action, delete_paths,
    delete_selected_to_trash, open_removable_source, open_stats_photo, refresh_copy_preview,
    refresh_removable_drives, schedule_copy_preview_refresh, select_stats_species, set_color_label,
    set_copy_dest, set_copy_pair_raw, set_copy_scope, set_flag, set_rating, start_copy,
    start_recognition, start_region_recognition, start_scan,
};
