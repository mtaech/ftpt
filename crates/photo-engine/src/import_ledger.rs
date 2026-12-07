//! 照片导入跨会话去重账本与 192KB 首中尾采样快哈希（全同步，零外部哈希依赖）。
//!
//! 存放位置：`config_dir/import_ledger.db`（本地配置目录，绝不写入可移动存储卡）。
//!
//! 分层去重：
//! - **L1（零读卡 O(1)）**：查 `(volume_id, src_rel_path, file_size, mtime_secs)`，整卷一次 SQL 预加载；
//! - **L2（极速采样 ~192KB）**：`fast_file_hash` 读取 `head 64KB + mid 64KB + tail 64KB` 与精确文件大小做标准 SHA-256，
//!   避免对 40MB+ RAW 全文件逐字节双读。

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use parking_lot::Mutex;
use rusqlite_migration::{M, Migrations};
use thiserror::Error;

/// 快速采样哈希窗口大小（每段 64KB，首+中+尾合计 192KB）。
const FAST_HASH_WINDOW: usize = 64 * 1024;
/// 小于等于此阈值（192KB）的文件直接全量读取参与哈希。
const FAST_HASH_FULL_THRESHOLD: u64 = (FAST_HASH_WINDOW * 3) as u64;

#[derive(Error, Debug)]
pub enum LedgerError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Migration error: {0}")]
    Migration(#[from] rusqlite_migration::Error),
}

/// 写入账本的单条已导入文件记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    /// 来源卷稳定标识（如 Linux UUID / Windows 卷序列号 / 路径回退键）
    pub volume_id: String,
    /// 来源文件相对来源根（或挂载点）的正斜杠路径
    pub src_rel_path: String,
    pub file_size: u64,
    pub mtime_secs: i64,
    /// 192KB 首中尾采样 SHA-256（小写 64 字符 hex）
    pub fast_hash: Option<String>,
    /// 落地后的目标完整路径
    pub dest_path: String,
}

fn ledger_migrations() -> Migrations<'static> {
    Migrations::new(vec![M::up(
        "CREATE TABLE IF NOT EXISTS imported_files (
            id           INTEGER PRIMARY KEY AUTOINCREMENT,
            volume_id    TEXT NOT NULL,
            src_rel_path TEXT NOT NULL,
            file_size    INTEGER NOT NULL,
            mtime_secs   INTEGER NOT NULL,
            fast_hash    TEXT,
            dest_path    TEXT NOT NULL,
            imported_at  TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_imported_l1
            ON imported_files (volume_id, src_rel_path, file_size, mtime_secs);
        CREATE INDEX IF NOT EXISTS idx_imported_l2
            ON imported_files (file_size, fast_hash);",
    )])
}

/// 跨会话导入账本（SQLite，全同步）。
pub struct ImportLedger {
    conn: Mutex<rusqlite::Connection>,
}

impl ImportLedger {
    /// 打开或创建指定路径的账本数据库。
    pub fn open(db_path: &Path) -> Result<Self, LedgerError> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut conn = rusqlite::Connection::open(db_path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        ledger_migrations().to_latest(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// 在配置目录下打开默认账本 `<config_dir>/import_ledger.db`。
    pub fn open_in_config_dir(config_dir: &Path) -> Result<Self, LedgerError> {
        Self::open(&config_dir.join("import_ledger.db"))
    }

    /// 一次性加载某卷的全部 L1 已导入指纹：`(src_rel_path, file_size, mtime_secs) -> dest_path`。
    /// 规划阶段一次查询替代 N 次点查，零读卡判定「上次已导」。
    pub fn load_volume_l1_map(
        &self,
        volume_id: &str,
    ) -> Result<HashMap<(String, u64, i64), String>, LedgerError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT src_rel_path, file_size, mtime_secs, dest_path
             FROM imported_files
             WHERE volume_id = ?1
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(rusqlite::params![volume_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (rel, size, mtime, dest) = row?;
            if let Ok(size_u64) = u64::try_from(size) {
                map.insert((rel, size_u64, mtime), dest);
            }
        }
        Ok(map)
    }

    /// L1 单条查询：同卷、同相对路径、同大小、同 mtime。
    pub fn find_by_l1(
        &self,
        volume_id: &str,
        src_rel_path: &str,
        file_size: u64,
        mtime_secs: i64,
    ) -> Result<Option<String>, LedgerError> {
        let conn = self.conn.lock();
        let normalized = src_rel_path.replace('\\', "/");
        let mut stmt = conn.prepare_cached(
            "SELECT dest_path FROM imported_files
             WHERE volume_id = ?1 AND src_rel_path = ?2 AND file_size = ?3 AND mtime_secs = ?4
             ORDER BY id DESC LIMIT 1",
        )?;
        match stmt.query_row(
            rusqlite::params![
                volume_id,
                normalized,
                i64::try_from(file_size).unwrap_or(i64::MAX),
                mtime_secs
            ],
            |row| row.get::<_, String>(0),
        ) {
            Ok(dest) => Ok(Some(dest)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// 一次性加载账本中所有已知带 `fast_hash` 记录的文件字节数集合（命中 `idx_imported_l2` 索引）。
    /// 供 `plan_import` 预过滤：新卡照片若其文件大小不在集合内，直接跳过 L2 192KB 采样读盘。
    pub fn load_known_file_sizes(&self) -> Result<HashSet<u64>, LedgerError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT file_size FROM imported_files WHERE fast_hash IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
        let mut sizes = HashSet::new();
        for row in rows {
            if let Ok(sz) = u64::try_from(row?) {
                sizes.insert(sz);
            }
        }
        Ok(sizes)
    }

    /// L2 单条查询：同文件大小 + 同 192KB 首中尾采样哈希（跨路径/改模板/重挂卷均可命中）。
    pub fn find_by_fast_hash(
        &self,
        file_size: u64,
        fast_hash: &str,
    ) -> Result<Option<String>, LedgerError> {
        if fast_hash.is_empty() {
            return Ok(None);
        }
        let conn = self.conn.lock();
        let mut stmt = conn.prepare_cached(
            "SELECT dest_path FROM imported_files
             WHERE file_size = ?1 AND fast_hash = ?2
             ORDER BY id DESC LIMIT 1",
        )?;
        match stmt.query_row(
            rusqlite::params![i64::try_from(file_size).unwrap_or(i64::MAX), fast_hash],
            |row| row.get::<_, String>(0),
        ) {
            Ok(dest) => Ok(Some(dest)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// 单事务批量写入已导入文件记录。
    pub fn record_batch(&self, entries: &[LedgerEntry]) -> Result<usize, LedgerError> {
        if entries.is_empty() {
            return Ok(0);
        }
        let now = chrono::Utc::now().to_rfc3339();
        let conn = self.conn.lock();
        let tx = conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO imported_files
                    (volume_id, src_rel_path, file_size, mtime_secs, fast_hash, dest_path, imported_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for entry in entries {
                let rel = entry.src_rel_path.replace('\\', "/");
                stmt.execute(rusqlite::params![
                    entry.volume_id,
                    rel,
                    i64::try_from(entry.file_size).unwrap_or(i64::MAX),
                    entry.mtime_secs,
                    entry.fast_hash,
                    entry.dest_path,
                    now
                ])?;
            }
        }
        tx.commit()?;
        Ok(entries.len())
    }

    /// 返回账本总记录数（诊断/测试用）。
    pub fn count(&self) -> Result<usize, LedgerError> {
        let conn = self.conn.lock();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM imported_files", [], |row| row.get(0))?;
        Ok(usize::try_from(n).unwrap_or(0))
    }
}

/// 192KB 首中尾采样确定性哈希（标准 SHA-256，绝不跟随符号链接）：
/// - 拒绝符号链接与非常规文件，防止借目标符号链接越界读取外部文件；
/// - 文件 `<= 192KB` 读全文件；大于 192KB 采样 `head 64KB + mid 64KB + tail 64KB`；
/// - 将域分隔标签与精确文件字节数一并混入摘要，输出 64 位小写 hex 字符串。
pub fn fast_file_hash(path: &Path) -> std::io::Result<String> {
    let lmeta = std::fs::symlink_metadata(path)?;
    if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("拒绝为符号链接或非常规文件计算快速哈希: {}", path.display()),
        ));
    }
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();

    let mut hasher = Sha256::new();
    hasher.update(b"pt-fast-hash-v1:");
    hasher.update(&size.to_le_bytes());

    let mut buf = vec![0u8; FAST_HASH_WINDOW];
    if size <= FAST_HASH_FULL_THRESHOLD {
        loop {
            let n = read_up_to(&mut file, &mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
    } else {
        // 1) 头部 64KB
        let n = read_up_to(&mut file, &mut buf)?;
        hasher.update(&buf[..n]);

        // 2) 中部 64KB
        let mid_off = (size / 2).saturating_sub((FAST_HASH_WINDOW / 2) as u64);
        file.seek(SeekFrom::Start(mid_off))?;
        let n = read_up_to(&mut file, &mut buf)?;
        hasher.update(&buf[..n]);

        // 3) 尾部 64KB
        let tail_off = size.saturating_sub(FAST_HASH_WINDOW as u64);
        file.seek(SeekFrom::Start(tail_off))?;
        let n = read_up_to(&mut file, &mut buf)?;
        hasher.update(&buf[..n]);
    }

    Ok(hasher.finalize_hex())
}

fn read_up_to(file: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

// ============================================================================
// 零依赖纯 Rust 标准 SHA-256（FIPS 180-4，跨平台/跨编译器版本完全确定）
// ============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                let blk = self.block;
                self.compress(&blk);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            self.compress(&blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    fn compress(&mut self, blk: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([blk[i * 4], blk[i * 4 + 1], blk[i * 4 + 2], blk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            let blk = self.block;
            self.compress(&blk);
            self.block = [0u8; 64];
            self.block_len = 0;
        } else {
            self.block[self.block_len..56].fill(0);
        }
        self.block[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let blk = self.block;
        self.compress(&blk);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{word:08x}");
        }
        hex
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_sha256_standard_vectors() {
        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            h.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let h_empty = Sha256::new();
        assert_eq!(
            h_empty.finalize_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn test_fast_file_hash_detects_head_mid_tail_changes_and_rejects_symlink() {
        let dir = TempDir::new().unwrap();
        let big_len = 300 * 1024;
        let base = vec![0x42u8; big_len];
        let p1 = dir.path().join("a.raw");
        let p2 = dir.path().join("b.raw");
        std::fs::write(&p1, &base).unwrap();
        std::fs::write(&p2, &base).unwrap();
        let h1 = fast_file_hash(&p1).unwrap();
        assert_eq!(h1.len(), 64);
        assert_eq!(h1, fast_file_hash(&p2).unwrap());

        // 改头部、中部、尾部任一字节都会变哈希
        for idx in [0usize, big_len / 2, big_len - 1] {
            let mut mutated = base.clone();
            mutated[idx] ^= 0x01;
            std::fs::write(&p2, &mutated).unwrap();
            assert_ne!(h1, fast_file_hash(&p2).unwrap(), "修改偏移 {idx} 必须改变快哈希");
        }

        #[cfg(unix)]
        {
            let link = dir.path().join("link.raw");
            std::os::unix::fs::symlink(&p1, &link).unwrap();
            assert!(fast_file_hash(&link).is_err(), "绝不能跟随符号链接算哈希");
        }
    }

    #[test]
    fn test_ledger_l1_and_l2_roundtrip() {
        let dir = TempDir::new().unwrap();
        let ledger = ImportLedger::open_in_config_dir(dir.path()).unwrap();
        assert_eq!(ledger.count().unwrap(), 0);

        let entry = LedgerEntry {
            volume_id: "uuid:CARD-001".into(),
            src_rel_path: r"DCIM\100CANON\IMG_0001.JPG".into(),
            file_size: 4096,
            mtime_secs: 1_700_000_000,
            fast_hash: Some("deadbeef".repeat(8)),
            dest_path: "/photos/2026/IMG_0001.JPG".into(),
        };
        assert_eq!(ledger.record_batch(&[entry.clone()]).unwrap(), 1);
        assert_eq!(ledger.count().unwrap(), 1);

        // L1 批量预加载与单条查询均支持正斜杠归一化
        let map = ledger.load_volume_l1_map("uuid:CARD-001").unwrap();
        assert_eq!(
            map.get(&("DCIM/100CANON/IMG_0001.JPG".to_string(), 4096, 1_700_000_000))
                .map(String::as_str),
            Some("/photos/2026/IMG_0001.JPG")
        );
        assert_eq!(
            ledger
                .find_by_l1("uuid:CARD-001", "DCIM/100CANON/IMG_0001.JPG", 4096, 1_700_000_000)
                .unwrap()
                .as_deref(),
            Some("/photos/2026/IMG_0001.JPG")
        );
        // L2 按 size + fast_hash 命中，且已知大小集合精准包含 4096
        let sizes = ledger.load_known_file_sizes().unwrap();
        assert!(sizes.contains(&4096));
        assert!(!sizes.contains(&9999));
        assert_eq!(
            ledger
                .find_by_fast_hash(4096, &"deadbeef".repeat(8))
                .unwrap()
                .as_deref(),
            Some("/photos/2026/IMG_0001.JPG")
        );
    }
}
