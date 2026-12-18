use crate::protocol::ControlMessage;
use arboard::Clipboard;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use xxhash_rust::xxh3::xxh3_64;

const MAX_CLIPBOARD_TEXT_LEN: usize = 2 * 1024 * 1024; // 2 MB

#[derive(Clone)]
pub struct ClipboardBridge {
    last_hash: Arc<AtomicU64>,
    enabled: Arc<AtomicBool>,
}

impl ClipboardBridge {
    pub fn new(initial_enabled: bool) -> Self {
        // 初始化时记录当前本机剪贴板哈希，避免刚连上就把旧剪贴板冲掉对方
        let init_hash = Clipboard::new()
            .ok()
            .and_then(|mut cb| cb.get_text().ok())
            .map(|t| xxh3_64(t.as_bytes()))
            .unwrap_or(0);

        Self {
            last_hash: Arc::new(AtomicU64::new(init_hash)),
            enabled: Arc::new(AtomicBool::new(initial_enabled)),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// 收到远端发来的剪贴板文本时写入本机剪贴板，并记录哈希防止回环发送
    pub fn apply_remote_text(&self, text: String, content_hash: u64) {
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_LEN {
            return;
        }
        self.last_hash.store(content_hash, Ordering::SeqCst);
        std::thread::spawn(move || {
            if let Ok(mut cb) = Clipboard::new() {
                let _ = cb.set_text(text);
            }
        });
    }

    /// 启动本机剪贴板变更轮询任务，当控制通道关闭或 stop_flag 置位时自动退出
    pub fn spawn_watcher(
        &self,
        ctrl_tx: mpsc::Sender<ControlMessage>,
        stop_flag: Arc<AtomicBool>,
    ) {
        let last_hash = self.last_hash.clone();
        let enabled = self.enabled.clone();

        std::thread::spawn(move || {
            let mut clipboard = Clipboard::new().ok();
            while !stop_flag.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(650));
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                if !enabled.load(Ordering::Relaxed) {
                    continue;
                }
                if clipboard.is_none() {
                    clipboard = Clipboard::new().ok();
                }
                if let Some(cb) = clipboard.as_mut() {
                    if let Ok(text) = cb.get_text() {
                        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_LEN {
                            continue;
                        }
                        let h = xxh3_64(text.as_bytes());
                        let prev = last_hash.load(Ordering::SeqCst);
                        if h != 0 && h != prev {
                            last_hash.store(h, Ordering::SeqCst);
                            if ctrl_tx
                                .blocking_send(ControlMessage::ClipboardText {
                                    text,
                                    content_hash: h,
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            }
        });
    }
}
