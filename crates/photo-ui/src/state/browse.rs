//! 浏览进度与标记后导航。观察实体通知，不在 render 中写配置；弱实体定时器去抖保存。
use super::{AppState, ViewMode};
use gpui_kit::{Context, Subscription};
use photo_config::{BrowsePosition, BrowseView, MAX_BROWSE_POSITIONS};
use std::path::Path;
use std::time::Duration;

impl AppState {
    pub(crate) fn init_browse_watch(&mut self, cx: &mut Context<Self>) {
        let entity = cx.entity();
        let observer: Subscription = cx.observe(&entity, |state, _entity, cx| {
            if state.remember_current_browse_position() {
                state.queue_browse_save(cx);
            }
        });
        self._browse_observer = Some(observer);
    }

    pub(crate) fn remember_current_browse_position(&mut self) -> bool {
        if !self.app_config.remember_browse_position
            || self.is_scanning
            || self.browse_loaded_generation != Some(self.scan_generation)
            || self.pending_select_path.is_some()
        {
            return false;
        }
        let view = match self.view_mode {
            ViewMode::Grid => BrowseView::Grid,
            ViewMode::Preview => BrowseView::Preview,
            _ => return false,
        };
        let Some(dir) = self.current_dir.as_ref() else {
            return false;
        };
        let Some(meta) = self.primary_selected_meta() else {
            return false;
        };
        let Ok(relative) = Path::new(&meta.primary_path).strip_prefix(dir) else {
            return false;
        };
        let relative = relative.to_string_lossy().to_string();
        let relative = if cfg!(windows) {
            relative.replace('\\', "/")
        } else {
            relative
        };
        let position = BrowsePosition::new(
            dir.to_string_lossy().to_string(),
            relative,
            self.scan_recursive,
            view,
        );
        if !position.is_valid() {
            return false;
        }
        let index = self
            .app_config
            .browse_positions
            .iter()
            .position(|p| p.directory == position.directory);
        if let Some(index) = index {
            if index == 0 && self.app_config.browse_positions[index] == position {
                return false;
            }
            self.app_config.browse_positions.remove(index);
        }
        self.app_config.browse_positions.insert(0, position);
        self.app_config
            .browse_positions
            .truncate(MAX_BROWSE_POSITIONS);
        self.browse_save_seq = self.browse_save_seq.wrapping_add(1);
        self.browse_dirty = true;
        true
    }

    fn queue_browse_save(&mut self, cx: &mut Context<Self>) {
        let seq = self.browse_save_seq;
        cx.spawn(
            async move |weak: gpui_kit::WeakEntity<Self>, async_cx: &mut gpui_kit::AsyncApp| {
                async_cx
                    .background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let _ = weak.update(async_cx, |state, cx| {
                    if state.browse_save_seq == seq && !state.flush_browse_position() {
                        cx.notify();
                    }
                });
            },
        )
        .detach();
    }

    /// 换目录/正常退出的补写；写入当前配置，不把旧异步快照覆盖到新设置上。
    pub(crate) fn flush_browse_position(&mut self) -> bool {
        if !self.browse_dirty {
            return true;
        }
        let result = (|| -> Result<(), String> {
            let path = photo_config::determine_config_path().map_err(|e| e.to_string())?;
            photo_config::save_config(&path, &self.app_config.clone().clamped())
                .map_err(|e| e.to_string())
        })();
        match result {
            Ok(()) => {
                self.browse_dirty = false;
                true
            }
            Err(error) => {
                tracing::warn!("保存浏览设置失败：{error}");
                self.set_status_message(format!("保存浏览设置失败：{error}"));
                false
            }
        }
    }

    pub(crate) fn set_remember_browse_position(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.app_config.remember_browse_position = enabled;
        self.browse_save_seq = self.browse_save_seq.wrapping_add(1);
        if !enabled {
            self.app_config.browse_positions.clear();
            self.browse_dirty = false;
        } else {
            self.remember_current_browse_position();
        }
        self.browse_dirty = true;
        self.flush_browse_position();
        cx.notify();
    }

    pub(crate) fn set_auto_advance_after_mark(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.app_config.auto_advance_after_mark = enabled;
        self.browse_dirty = true;
        self.browse_save_seq = self.browse_save_seq.wrapping_add(1);
        self.flush_browse_position();
        cx.notify();
    }

    pub(crate) fn auto_advance_target(&self) -> Option<usize> {
        if !self.app_config.auto_advance_after_mark
            || self.view_mode != ViewMode::Preview
            || self.is_scanning
        {
            return None;
        }
        crate::model::culling::next_group_after_mark(
            &self.stack_groups,
            self.primary_selected_index(),
            self.selected_indices.len(),
        )
    }

    pub(crate) fn apply_auto_advance(&mut self, target: Option<usize>) {
        if let Some(index) = target.filter(|index| self.display_order.contains(index)) {
            if let Some(group) = self
                .stack_groups
                .iter_mut()
                .find(|g| g.members.contains(&index))
            {
                group.active = index;
            }
            self.select_single(index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use photo_domain::{Capture, CaptureMeta, ImageFormat, SourceFile};

    #[test]
    fn test_drop_supplements_latest_position_before_debounce() {
        if std::env::var_os("PHOTO_BROWSE_DROP_CHILD").is_some() {
            // env 由父进程在启动本测试进程前设置，不在并行测试中更改全局环境。
            let photos =
                std::path::PathBuf::from(std::env::var_os("PHOTO_BROWSE_DROP_PHOTOS").unwrap());
            let mut state = AppState::new();
            state.current_dir = Some(photos.clone());
            state.items = ["first.jpg", "last.jpg"]
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    CaptureMeta::from_capture(
                        &Capture {
                            base_name: name.to_string(),
                            primary_index: 0,
                            source_files: vec![SourceFile {
                                path: photos.join(name),
                                format: ImageFormat::Jpeg,
                                file_size: Some(7),
                            }],
                        },
                        index,
                    )
                })
                .collect();
            state.recompute_pipeline();
            state.browse_loaded_generation = Some(state.scan_generation);
            state.view_mode = ViewMode::Preview;
            state.select_single(1);
            // 不通知、不等待定时器，也不手动调用保存；直接执行实际的 AppState::Drop。
            drop(state);
            let path = photo_config::determine_config_path().unwrap();
            let config = photo_config::load_config(&path).unwrap();
            assert!(
                config
                    .browse_positions
                    .iter()
                    .any(|p| p.directory == photos.to_string_lossy()
                        && p.relative_path == "last.jpg"
                        && p.view == BrowseView::Preview)
            );
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "pt-browse-drop-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let photos = root.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        for name in ["first.jpg", "last.jpg"] {
            std::fs::write(photos.join(name), b"fixture").unwrap();
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "state::browse::tests::test_drop_supplements_latest_position_before_debounce",
                "--nocapture",
            ])
            .env("PHOTO_BROWSE_DROP_CHILD", "1")
            .env("PHOTO_BROWSE_DROP_PHOTOS", &photos)
            .env("PHOTO_CONFIG_DIR", root.join("config"))
            .env("PHOTO_DATA_DIR", root.join("isolated-data-root"))
            .status()
            .unwrap();
        assert!(status.success());
        let config = photo_config::load_config(&root.join("config/config.toml")).unwrap();
        assert_eq!(config.browse_positions[0].relative_path, "last.jpg");
    }
}
