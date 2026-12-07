//! 有界 LRU 图片解码缓存（实现 `gpui_kit::ImageCache`）。
//!
//! GPUI 默认的全局图片加载路径会把所有解码后的 `RenderImage` 放进无界
//! `App.loading_assets`，浏览上千张缩略图或大图时 RAM/VRAM 只增不减。
//! 本缓存通过固定容量上限 + LRU 淘汰 + 淘汰/清理/释放时显式 `cx.drop_image`，
//! 将纹理与像素内存严格控制在预算内。

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::{
    App, AppContext as _, Asset as _, AssetLogger, Entity, ImageAssetLoader, ImageCache,
    ImageCacheError, RenderImage, Resource, Task, WeakEntity, Window, hash,
};

enum Slot {
    Loading(#[allow(dead_code)] Task<()>),
    Loaded(Result<Arc<RenderImage>, ImageCacheError>),
}

struct CacheEntry {
    token: u64,
    last_used: u64,
    slot: Slot,
}

/// 淘汰决策所需的轻量元数据（与 GPUI 运行时解耦，便于单元测试覆盖）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EvictMeta {
    last_used: u64,
    is_error: bool,
}

/// 选择要淘汰的缓存键：优先淘汰加载失败项（`Loaded(Err(_))`），其次按最久未用（`last_used` 最小）淘汰。
fn select_eviction_key<K: Copy>(items: impl IntoIterator<Item = (K, EvictMeta)>) -> Option<K> {
    items
        .into_iter()
        .min_by_key(|(_, meta)| (!meta.is_error, meta.last_used))
        .map(|(k, _)| k)
}

/// 有界 LRU 图片缓存：用于网格/胶片条/导入缩略图与原图预览，避免纹理与内存无限增长。
pub struct LruImageCache {
    self_handle: WeakEntity<Self>,
    capacity: usize,
    tick: u64,
    next_token: u64,
    entries: HashMap<u64, CacheEntry>,
}

impl std::fmt::Debug for LruImageCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LruImageCache")
            .field("capacity", &self.capacity)
            .field("len", &self.entries.len())
            .finish()
    }
}

impl LruImageCache {
    /// 创建容量为 `capacity`（至少为 1）的 LRU 图片缓存，并注册实体释放时的显式纹理清理。
    pub fn new(capacity: usize, cx: &mut App) -> Entity<Self> {
        let capacity = capacity.max(1);
        let entity = cx.new(|cx| Self {
            self_handle: cx.weak_entity(),
            capacity,
            tick: 0,
            next_token: 0,
            entries: HashMap::with_capacity(capacity.min(256)),
        });
        cx.observe_release(&entity, |cache, cx| {
            cache.clear(None, cx);
        })
        .detach();
        entity
    }

    /// 清空全部缓存条目并从所有窗口图集中释放已加载纹理。
    ///
    /// 在渲染/窗口更新回调外调用时 `window` 传 `None`；若当前窗口正处于借出状态
    /// （如 `ImageCache::load` 或 `on_next_frame` 内），必须传入 `Some(window)`。
    pub fn clear(&mut self, mut window: Option<&mut Window>, cx: &mut App) {
        let drained = std::mem::take(&mut self.entries);
        for (_, entry) in drained {
            if let Slot::Loaded(Ok(img)) = entry.slot {
                cx.drop_image(img, window.as_deref_mut());
            }
        }
    }

    /// 当前缓存条目数（含加载中与已加载）。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 缓存是否为空。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn allocate_token(&mut self) -> u64 {
        self.next_token = self.next_token.wrapping_add(1);
        self.next_token
    }

    fn evict_if_full(&mut self, window: &mut Window, cx: &mut App) {
        while self.entries.len() >= self.capacity {
            let victim = select_eviction_key(self.entries.iter().map(|(&key, entry)| {
                let is_error = matches!(entry.slot, Slot::Loaded(Err(_)));
                (
                    key,
                    EvictMeta {
                        last_used: entry.last_used,
                        is_error,
                    },
                )
            }));
            let Some(victim_key) = victim else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim_key)
                && let Slot::Loaded(Ok(img)) = removed.slot
            {
                // load() 内当前窗口处于借出状态，必须显式传入 Some(window) 才能释放当前窗口图集中的纹理
                cx.drop_image(img, Some(window));
            }
        }
    }
}

impl ImageCache for LruImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = hash(resource);

        if self.entries.contains_key(&key) {
            let now = self.next_tick();
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.last_used = now;
                return match &entry.slot {
                    Slot::Loading(_) => None,
                    Slot::Loaded(res) => Some(res.clone()),
                };
            }
        }

        self.evict_if_full(window, cx);

        let now = self.next_tick();
        let token = self.allocate_token();
        let fut = AssetLogger::<ImageAssetLoader>::load(resource.clone(), cx);
        let bg = cx.background_executor().spawn(fut);
        let view_entity = window.current_view();
        let self_handle = self.self_handle.clone();

        let fg_task = window.spawn(cx, async move |cx| {
            let res = bg.await;
            cx.on_next_frame(move |window, cx| {
                let mut orphan_image: Option<Arc<RenderImage>> = None;
                let mut stored = false;
                if let Some(cache_entity) = self_handle.upgrade() {
                    cache_entity.update(cx, |cache, _cx| {
                        if let Some(entry) = cache.entries.get_mut(&key)
                            && entry.token == token
                        {
                            entry.slot = Slot::Loaded(res.clone());
                            stored = true;
                        }
                    });
                }
                if !stored && let Ok(img) = res {
                    orphan_image = Some(img);
                }
                if let Some(img) = orphan_image {
                    cx.drop_image(img, Some(window));
                }
                cx.notify(view_entity);
            });
        });

        self.entries.insert(
            key,
            CacheEntry {
                token,
                last_used: now,
                slot: Slot::Loading(fg_task),
            },
        );
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 纯内存 LRU 状态机测试替身：复现 `LruImageCache` 的容量上限、访问续期与错误优先淘汰逻辑。
    struct MockLru {
        capacity: usize,
        tick: u64,
        entries: HashMap<u64, EvictMeta>,
    }

    impl MockLru {
        fn new(capacity: usize) -> Self {
            Self {
                capacity: capacity.max(1),
                tick: 0,
                entries: HashMap::new(),
            }
        }

        fn next_tick(&mut self) -> u64 {
            self.tick += 1;
            self.tick
        }

        fn access_or_insert(&mut self, key: u64, is_error: bool) -> Option<u64> {
            if self.entries.contains_key(&key) {
                let now = self.next_tick();
                if let Some(meta) = self.entries.get_mut(&key) {
                    meta.last_used = now;
                }
                return None;
            }
            let mut evicted = None;
            if self.entries.len() >= self.capacity {
                evicted = select_eviction_key(self.entries.iter().map(|(&k, &m)| (k, m)));
                if let Some(k) = evicted {
                    self.entries.remove(&k);
                }
            }
            let now = self.next_tick();
            self.entries.insert(
                key,
                EvictMeta {
                    last_used: now,
                    is_error,
                },
            );
            evicted
        }
    }

    #[test]
    fn test_lru_capacity_cap_and_recency_refresh() {
        let mut lru = MockLru::new(3);
        assert_eq!(lru.access_or_insert(1, false), None);
        assert_eq!(lru.access_or_insert(2, false), None);
        assert_eq!(lru.access_or_insert(3, false), None);
        assert_eq!(lru.entries.len(), 3);

        // 命中 1：刷新 1 的最近使用时间，此时最久未用变为 2
        assert_eq!(lru.access_or_insert(1, false), None);

        // 插入 4：应淘汰 2，保持容量上限 3
        assert_eq!(lru.access_or_insert(4, false), Some(2));
        assert_eq!(lru.entries.len(), 3);
        assert!(lru.entries.contains_key(&1));
        assert!(!lru.entries.contains_key(&2));
        assert!(lru.entries.contains_key(&3));
        assert!(lru.entries.contains_key(&4));
    }

    #[test]
    fn test_lru_evicts_errors_before_valid_entries() {
        let mut lru = MockLru::new(3);
        // 1 正常且最早
        assert_eq!(lru.access_or_insert(1, false), None);
        // 2 失败且较新
        assert_eq!(lru.access_or_insert(2, true), None);
        // 3 正常且最新
        assert_eq!(lru.access_or_insert(3, false), None);

        // 满载插入 4：虽然 1 更旧，但 2 是失败项，应优先淘汰 2
        assert_eq!(lru.access_or_insert(4, false), Some(2));
        assert!(lru.entries.contains_key(&1));
        assert!(!lru.entries.contains_key(&2));
        assert!(lru.entries.contains_key(&3));
        assert!(lru.entries.contains_key(&4));
    }

    #[test]
    fn test_lru_evicts_oldest_error_among_multiple_errors() {
        let mut lru = MockLru::new(3);
        assert_eq!(lru.access_or_insert(10, true), None);
        assert_eq!(lru.access_or_insert(20, false), None);
        assert_eq!(lru.access_or_insert(30, true), None);

        // 多个失败项时先淘汰更旧的 10
        assert_eq!(lru.access_or_insert(40, false), Some(10));
        assert!(!lru.entries.contains_key(&10));
        assert!(lru.entries.contains_key(&30));

        // 再次满载应淘汰剩下的失败项 30，而不是更早但正常的 20
        assert_eq!(lru.access_or_insert(50, false), Some(30));
        assert!(lru.entries.contains_key(&20));
        assert!(!lru.entries.contains_key(&30));
    }
}
