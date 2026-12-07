//! 右侧边栏面板模块（信息 / 调整 / 校核 / 保存 + 共享视觉原语）。

pub mod adjustments;
pub mod components;
pub mod copy;
pub mod info;
pub mod subject_review;

pub use adjustments::render_adjustments_tab;
pub use copy::render_copy_panel;
pub use info::render_info_tab;
pub use subject_review::render_subject_review_panel;
