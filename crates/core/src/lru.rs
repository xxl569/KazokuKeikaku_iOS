//! 字节级 LRU 缓存（默认上限 80MB，支持系统内存告警一键裁剪）

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// 默认图像解码缓存上限：80 MB（严格守卫 3GB iPhone 8 Plus 防 Jetsam 预算）
pub const DEFAULT_LRU_LIMIT_BYTES: usize = 80 * 1024 * 1024;

/// 可计算内存占用字节数的缓存值约束
pub trait ByteSize {
    fn byte_size(&self) -> usize;
}

impl ByteSize for Vec<u8> {
    fn byte_size(&self) -> usize {
        self.len()
    }
}

struct Entry<V> {
    value: V,
    bytes: usize,
    generation: u64,
}

/// 基于字节预算的 LRU 缓存（零第三方依赖，O(1) 均摊读写与按需淘汰）
pub struct ByteLruCache<K, V> {
    max_bytes: usize,
    current_bytes: usize,
    gen_counter: u64,
    map: HashMap<K, Entry<V>>,
    order: VecDeque<(K, u64)>,
}

impl<K, V> ByteLruCache<K, V>
where
    K: Eq + Hash + Clone,
    V: ByteSize,
{
    /// 创建指定字节上限的 LRU 缓存
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            gen_counter: 0,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// 以默认 80MB 上限创建缓存
    pub fn with_default_limit() -> Self {
        Self::new(DEFAULT_LRU_LIMIT_BYTES)
    }

    /// 当前已占用的总字节数
    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    /// 最大字节上限
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// 当前缓存条目数
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// 查询缓存并刷新最近访问时间
    pub fn get(&mut self, key: &K) -> Option<&V> {
        if !self.map.contains_key(key) {
            return None;
        }
        self.gen_counter = self.gen_counter.wrapping_add(1);
        let gen = self.gen_counter;
        if let Some(entry) = self.map.get_mut(key) {
            entry.generation = gen;
            self.order.push_back((key.clone(), gen));
        }
        self.compact_order_if_needed();
        self.map.get(key).map(|e| &e.value)
    }

    /// 写入或更新缓存，并在超出预算时淘汰最久未使用项
    pub fn insert(&mut self, key: K, value: V) {
        let bytes = value.byte_size();
        if let Some(old) = self.map.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.bytes);
        }
        // 单项大于总上限时直接不入缓存，避免反复驱逐抖动
        if bytes > self.max_bytes {
            return;
        }
        self.gen_counter = self.gen_counter.wrapping_add(1);
        let gen = self.gen_counter;
        self.current_bytes += bytes;
        self.map.insert(
            key.clone(),
            Entry {
                value,
                bytes,
                generation: gen,
            },
        );
        self.order.push_back((key, gen));
        self.evict_to_budget(self.max_bytes);
        self.compact_order_if_needed();
    }

    /// 按键精确删除（用于语言热切精准清理 UI 图缓存）
    pub fn remove(&mut self, key: &K) -> Option<V> {
        if let Some(old) = self.map.remove(key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.bytes);
            Some(old.value)
        } else {
            None
        }
    }

    /// 按谓词批量清理（如语言热切时一键清除所有受语言覆写影响的 UI 图）
    pub fn retain_keys<F>(&mut self, mut keep: F)
    where
        F: FnMut(&K) -> bool,
    {
        let mut new_bytes = 0usize;
        self.map.retain(|k, v| {
            let ok = keep(k);
            if ok {
                new_bytes += v.bytes;
            }
            ok
        });
        self.current_bytes = new_bytes;
        self.compact_order_if_needed();
    }

    /// 裁剪缓存至指定目标字节数
    pub fn evict_to_budget(&mut self, target_bytes: usize) {
        while self.current_bytes > target_bytes {
            let Some((k, gen)) = self.order.pop_front() else {
                break;
            };
            let is_live = self
                .map
                .get(&k)
                .map(|e| e.generation == gen)
                .unwrap_or(false);
            if is_live {
                if let Some(removed) = self.map.remove(&k) {
                    self.current_bytes = self.current_bytes.saturating_sub(removed.bytes);
                }
            }
        }
    }

    /// 响应系统内存告警（NOTIFICATION_OS_MEMORY_WARNING）或切后台：一键全清释放内存
    pub fn trim_all(&mut self) {
        self.map.clear();
        self.order.clear();
        self.current_bytes = 0;
    }

    fn compact_order_if_needed(&mut self) {
        if self.order.len() > self.map.len().saturating_mul(4).max(256) {
            self.order.retain(|(k, gen)| {
                self.map
                    .get(k)
                    .map(|e| e.generation == *gen)
                    .unwrap_or(false)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_byte_lru_eviction_and_trim() {
        let mut cache = ByteLruCache::<String, Vec<u8>>::new(100);
        cache.insert("a".into(), vec![0u8; 40]);
        cache.insert("b".into(), vec![0u8; 40]);
        assert_eq!(cache.current_bytes(), 80);
        // 访问 a 使其更新为最近使用
        assert!(cache.get(&"a".to_string()).is_some());
        // 插入 c(40B)，应淘汰 b 保留 a 和 c
        cache.insert("c".into(), vec![0u8; 40]);
        assert_eq!(cache.current_bytes(), 80);
        assert!(cache.get(&"a".to_string()).is_some());
        assert!(cache.get(&"b".to_string()).is_none());
        assert!(cache.get(&"c".to_string()).is_some());
        cache.trim_all();
        assert_eq!(cache.current_bytes(), 0);
        assert!(cache.is_empty());
    }
}
