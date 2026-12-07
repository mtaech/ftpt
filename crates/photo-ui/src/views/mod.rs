//! UI 视图组件模块。

pub mod activity_bar;
pub mod context_menu;
pub mod dialogs;
pub mod dock_panels;
pub mod filmstrip;
pub mod filter_bar;
pub mod grid;
pub mod header;
pub mod histogram;
pub mod left_panel;
pub mod preview;
pub mod right_panel;
pub mod scroll_area;
pub mod slideshow;
pub mod source_bar;
pub mod stats;
pub mod status_bar;
pub mod title_bar;

pub use activity_bar::render_left_activity_bar;
pub use context_menu::{render_photo_context_menu, run_context_menu_action};
pub use dock_panels::{DockPanel, DockPanelKind, create_dock};
pub use filmstrip::render_filmstrip;
pub use filter_bar::render_filter_bar;
pub use grid::render_photo_grid;
pub use header::render_header;
pub use histogram::render_histogram_card;
pub use left_panel::{render_batch_ops_tab, render_file_tree_tab};
pub use preview::render_photo_preview;
pub use right_panel::{
    render_adjustments_tab, render_copy_panel, render_info_tab, render_subject_review_panel,
};
pub use scroll_area::{scroll_area_h, scroll_area_v};
pub use slideshow::render_slideshow;
pub use source_bar::render_source_bar;
pub use stats::render_stats_view;
pub use status_bar::render_status_bar;
pub use title_bar::render_title_bar;
