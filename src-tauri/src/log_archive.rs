use super::{LOG_PAGE_BYTES, LOG_PAGE_SIZE, Output};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{
        Arc, Mutex,
        mpsc::{SyncSender, sync_channel},
    },
};

type Storage = Arc<Mutex<Option<File>>>;

/// 单运行周期临时归档上限（64 MiB）及回退内存保护上限，防止无界写盘或回退后 OOM。
const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FALLBACK_LINES: usize = 20_000;
const MAX_FALLBACK_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Archive {
    file: Storage,
    pages: BTreeMap<usize, Page>,
    pub(super) count: usize,
    pub(super) floor: usize,
    pub(super) hot_bytes: usize,
    pub(super) failed: bool,
    writer: Option<SyncSender<()>>,
}

#[derive(Clone)]
pub(super) enum Page {
    Writing(Arc<Vec<String>>),
    Stored(Storage, u64, usize, usize),
}

impl Archive {
    pub(super) fn page(&self, start: usize) -> Option<(usize, Page)> {
        if start < self.floor || start >= self.count {
            return None;
        }
        self.pages
            .range(..=start)
            .next_back()
            .map(|(&base, page)| (base, page.clone()))
    }

    pub(super) fn evict_fallback(&mut self, hot_lines: &mut Vec<String>) {
        self.evict_fallback_with_limits(hot_lines, MAX_FALLBACK_LINES, MAX_FALLBACK_BYTES);
    }

    fn evict_fallback_with_limits(
        &mut self,
        hot_lines: &mut Vec<String>,
        max_lines: usize,
        max_bytes: usize,
    ) {
        if !self.failed {
            return;
        }
        let mut mem_lines = hot_lines.len();
        let mut mem_bytes = self.hot_bytes;
        for page in self.pages.values() {
            if let Page::Writing(lines) = page {
                mem_lines += lines.len();
                mem_bytes += lines.iter().map(String::len).sum::<usize>();
            }
        }
        while mem_lines > max_lines || mem_bytes > max_bytes {
            if let Some((_, page)) = self.pages.pop_first() {
                self.floor = self
                    .pages
                    .first_key_value()
                    .map(|(&k, _)| k)
                    .unwrap_or(self.count);
                if let Page::Writing(lines) = page {
                    mem_lines = mem_lines.saturating_sub(lines.len());
                    let b: usize = lines.iter().map(String::len).sum();
                    mem_bytes = mem_bytes.saturating_sub(b);
                }
                continue;
            }
            if hot_lines.is_empty() {
                break;
            }
            let drop_count = (hot_lines.len() / 4).max(1);
            let mut dropped_bytes = 0usize;
            for line in hot_lines.drain(..drop_count) {
                dropped_bytes += line.len();
            }
            self.hot_bytes = self.hot_bytes.saturating_sub(dropped_bytes);
            self.count += drop_count;
            self.floor = self.count;
            mem_lines = mem_lines.saturating_sub(drop_count);
            mem_bytes = mem_bytes.saturating_sub(dropped_bytes);
        }
    }
}

pub(super) fn limited(lines: &[String]) -> &[String] {
    let mut bytes = 0;
    let count = lines
        .iter()
        .take(LOG_PAGE_SIZE)
        .enumerate()
        .take_while(|(index, line)| {
            bytes += line.len();
            *index == 0 || bytes <= LOG_PAGE_BYTES
        })
        .count();
    &lines[..count]
}

impl Page {
    pub(super) fn read(self, skip: usize) -> io::Result<Vec<String>> {
        let mut rows = match self {
            Self::Writing(lines) => return Ok(limited(&lines[skip..]).to_vec()),
            Self::Stored(storage, offset, size, count) => {
                let mut bytes = vec![0; size];
                {
                    let mut guard = storage.lock().unwrap();
                    let file = guard.as_mut().unwrap();
                    file.seek(SeekFrom::Start(offset))?;
                    file.read_exact(&mut bytes)?;
                }
                let rows = serde_json::from_slice::<Vec<String>>(&bytes)?;
                if rows.len() != count {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "历史日志行数不匹配",
                    ));
                }
                rows
            }
        };
        rows.truncate(skip + limited(&rows[skip..]).len());
        rows.drain(..skip);
        Ok(rows)
    }
}

fn append(storage: &Storage, lines: &[String]) -> io::Result<Page> {
    append_with_limit(storage, lines, MAX_ARCHIVE_BYTES)
}

fn append_with_limit(storage: &Storage, lines: &[String], max_bytes: u64) -> io::Result<Page> {
    let bytes = serde_json::to_vec(lines)?;
    let mut guard = storage.lock().unwrap();
    if guard.is_none() {
        *guard = Some(tempfile::tempfile()?);
    }
    let file = guard.as_mut().unwrap();
    let offset = file.seek(SeekFrom::End(0))?;
    if offset.saturating_add(bytes.len() as u64) > max_bytes {
        return Err(io::Error::other("单个运行周期日志归档已达体积上限"));
    }
    file.write_all(&bytes)?;
    Ok(Page::Stored(
        storage.clone(),
        offset,
        bytes.len(),
        lines.len(),
    ))
}

// stdout 和 stderr 可并发归档。先占定行号，写入期间仍从内存读取，不持有输出锁执行文件操作。
pub(super) fn spill(output: &Arc<Mutex<Output>>, mut out: std::sync::MutexGuard<'_, Output>) {
    if out.archive.failed
        || (out.lines.len() < LOG_PAGE_SIZE && out.archive.hot_bytes < LOG_PAGE_BYTES)
    {
        return;
    }
    let lines = Arc::new(std::mem::take(&mut out.lines));
    let base = out.archive.count;
    out.archive.count += lines.len();
    out.archive.hot_bytes = 0;
    out.archive.pages.insert(base, Page::Writing(lines));
    // 通道只传唤醒信号，积压页可直接读取。清屏或移除实例后发送端随归档释放。
    if out.archive.writer.is_none() {
        let (tx, rx) = sync_channel(1);
        let weak = Arc::downgrade(output);
        let storage = out.archive.file.clone();
        let mut next = base;
        let worker = std::thread::Builder::new().spawn(move || {
            while rx.recv().is_ok() {
                loop {
                    let Some(output) = weak.upgrade() else { return };
                    let lines = {
                        let out = output.lock().unwrap();
                        if !Arc::ptr_eq(&storage, &out.archive.file) {
                            return;
                        }
                        let Some(Page::Writing(lines)) = out.archive.pages.get(&next) else {
                            break;
                        };
                        lines.clone()
                    };
                    let result = append(&storage, &lines);
                    let mut out = output.lock().unwrap();
                    if !Arc::ptr_eq(&storage, &out.archive.file) {
                        return;
                    }
                    match result {
                        Ok(page) => {
                            out.archive.pages.insert(next, page);
                            next += lines.len();
                        }
                        Err(e) => {
                            out.archive.failed = true;
                            out.push_line(format!(
                                "[QuickLauncher] 临时日志写入失败，后续日志保留在内存中：{e}"
                            ));
                            return;
                        }
                    }
                }
            }
        });
        if let Err(e) = worker {
            out.archive.failed = true;
            out.push_line(format!(
                "[QuickLauncher] 无法启动日志归档，后续日志保留在内存中：{e}"
            ));
            return;
        }
        out.archive.writer = Some(tx);
    }
    let _ = out.archive.writer.as_ref().unwrap().try_send(());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Jobs, process::test_job, read_snapshot, read_snapshot_since};

    fn drained(output: &Mutex<Output>) {
        for _ in 0..500 {
            {
                let out = output.lock().unwrap();
                if out.archive.failed
                    || out
                        .archive
                        .pages
                        .values()
                        .all(|p| matches!(p, Page::Stored(..)))
                {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("归档超时");
    }

    #[test]
    fn slow_archive_does_not_block_pump_or_repopulate_clear() {
        let output = Arc::new(Mutex::new(Output::default()));
        let storage = output.lock().unwrap().archive.file.clone();
        let guard = storage.lock().unwrap();
        let mut out = output.lock().unwrap();
        out.push_line("a".repeat(LOG_PAGE_BYTES));
        out.push_line("second".into());
        spill(&output, out);
        let mut out = output.lock().unwrap();
        assert_eq!(out.archive.page(0).unwrap().1.read(0).unwrap().len(), 1);
        out.clear();
        drop(guard);
        assert_eq!(out.archive.count, 0);
    }

    #[test]
    fn valid_json_with_missing_rows_is_an_archive_error() {
        let storage = Storage::default();
        let page = append(&storage, &["a".into(), "b".into()]).unwrap();
        let mut guard = storage.lock().unwrap();
        let file = guard.as_mut().unwrap();
        file.rewind().unwrap();
        file.write_all(b"[]       ").unwrap();
        drop(guard);
        assert!(page.read(0).is_err());
    }

    #[test]
    fn unreadable_page_preserves_states_and_cursor() {
        let jobs = Jobs::default();
        let job = test_job("web", Default::default(), None);
        let output = job.output.clone();
        jobs.lock().unwrap().insert("web".into(), job);
        let mut out = output.lock().unwrap();
        out.push_line("a".repeat(LOG_PAGE_BYTES));
        spill(&output, out);
        drained(&output);
        let out = output.lock().unwrap();
        let epoch = out.epoch;
        out.archive
            .file
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .set_len(0)
            .unwrap();
        drop(out);
        let page = read_snapshot_since(&jobs, "web", Some(epoch), Some(0), true);
        assert!(page.log_error.is_some());
        assert!(page.states.contains_key("web"));
        assert_eq!(page.log_end, Some(0));
        assert!(!page.log_more);
        output.lock().unwrap().clear();
        assert!(read_snapshot(&jobs, "web").log_error.is_none());
    }

    #[test]
    fn concurrent_archive_round_trip_and_clear() {
        let jobs = Jobs::default();
        let job = test_job("web", Default::default(), None);
        let output = job.output.clone();
        jobs.lock().unwrap().insert("web".into(), job);
        std::thread::scope(|scope| {
            for stream in 0..2 {
                let output = output.clone();
                scope.spawn(move || {
                    for i in 0..50_000 {
                        let mut out = output.lock().unwrap();
                        out.push_line(format!("{stream}:{i} 中文"));
                        spill(&output, out);
                    }
                });
            }
        });
        drained(&output);
        {
            let out = output.lock().unwrap();
            assert!(out.lines.len() < LOG_PAGE_SIZE);
            assert!(
                out.archive
                    .pages
                    .values()
                    .all(|p| matches!(p, Page::Stored(..)))
            );
        }
        let mut page = read_snapshot(&jobs, "web");
        let mut index = [0, 0];
        loop {
            for line in page.lines {
                let stream = usize::from(line.starts_with("1:"));
                assert_eq!(line, format!("{stream}:{} 中文", index[stream]));
                index[stream] += 1;
            }
            if !page.log_more {
                break;
            }
            page = read_snapshot_since(&jobs, "web", page.log_epoch, page.log_end, true);
        }
        assert_eq!(index, [50_000, 50_000]);
        output.lock().unwrap().clear();
        let cleared = read_snapshot_since(&jobs, "web", page.log_epoch, page.log_end, true);
        assert_eq!(cleared.log_reset, Some(true));
        assert_eq!(cleared.log_end, Some(0));
        assert!(cleared.lines.is_empty());
    }

    #[test]
    fn archive_write_failure_keeps_page_and_reports_error() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let output = Arc::new(Mutex::new(Output::default()));
        let mut out = output.lock().unwrap();
        *out.archive.file.lock().unwrap() = Some(File::open(tmp.path()).unwrap());
        for i in 0..LOG_PAGE_SIZE {
            out.push_line(i.to_string());
        }
        spill(&output, out);
        drained(&output);
        let out = output.lock().unwrap();
        assert!(out.archive.failed);
        assert!(out.lines[0].contains("临时日志写入失败"));
        let (base, page) = out.archive.page(135).unwrap();
        assert_eq!(page.read(135 - base).unwrap()[0], "135");
    }

    #[test]
    fn archive_enforces_disk_limit_and_bounds_fallback_memory() {
        let storage = Storage::default();
        let small = append_with_limit(&storage, &["line-1".into()], 64).unwrap();
        assert_eq!(small.read(0).unwrap(), vec!["line-1"]);
        assert!(append_with_limit(&storage, &["x".repeat(128)], 64).is_err());

        let jobs = Jobs::default();
        let job = test_job("web", Default::default(), None);
        let output = job.output.clone();
        jobs.lock().unwrap().insert("web".into(), job);
        let floor = {
            let mut guard = output.lock().unwrap();
            let out = &mut *guard;
            out.archive.failed = true;
            out.failed = true;
            out.exited = true;
            out.evidence.record(10, "Caused by: OutOfMemoryError");
            for i in 0..200 {
                let text = format!("line-{i}");
                out.archive.hot_bytes += text.len();
                out.lines.push(text);
                out.archive
                    .evict_fallback_with_limits(&mut out.lines, 40, 1024 * 1024);
            }
            assert!(out.lines.len() <= 40);
            assert!(out.archive.floor > 0);
            assert_eq!(out.archive.count + out.lines.len(), 200);
            out.archive.floor
        };
        let snap = read_snapshot(&jobs, "web");
        assert!(snap.log_error.is_none());
        assert_eq!(snap.log_start, Some(floor as u64));
        assert_eq!(
            snap.lines.first().map(String::as_str),
            Some(format!("line-{floor}").as_str())
        );
        assert_eq!(snap.lines.last().map(String::as_str), Some("line-199"));
        assert_eq!(snap.log_end, Some(200));
        // 已被淘汰的诊断行号必须置空，避免前端按绝对行号越界或错位定位
        assert_eq!(snap.diagnosis.as_ref().unwrap().line, None);
        // 游标早于 floor 时必须触发 log_reset 并返回 log_start，避免静默拼接缺失段
        let stale = read_snapshot_since(&jobs, "web", snap.log_epoch, Some(5), true);
        assert_eq!(stale.log_reset, Some(true));
        assert_eq!(stale.log_start, Some(floor as u64));
    }
}
