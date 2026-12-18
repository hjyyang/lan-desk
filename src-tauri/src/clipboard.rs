use crate::protocol::ControlMessage;
use arboard::Clipboard;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;
use xxhash_rust::xxh3::xxh3_64;

const MAX_CLIPBOARD_TEXT_LEN: usize = 2 * 1024 * 1024; // 2 MB

/// 进程级持久剪贴板单例：
/// 1. 在 Linux (X11 / Wayland) 下保持选区所有者窗口常驻不销毁，防止写入后连接或线程退出导致剪贴板被清空；
/// 2. 在 Windows 下串行化读写调用，消除多线程并发 OpenClipboard 冲突丢数据。
fn shared_clipboard() -> &'static Mutex<Option<Clipboard>> {
    static INSTANCE: OnceLock<Mutex<Option<Clipboard>>> = OnceLock::new();
    INSTANCE.get_or_init(|| Mutex::new(Clipboard::new().ok()))
}

fn read_os_clipboard_text() -> Option<String> {
    let mut guard = shared_clipboard().lock().ok()?;
    if guard.is_none() {
        *guard = Clipboard::new().ok();
    }
    let cb = guard.as_mut()?;
    match cb.get_text() {
        Ok(t) => Some(t),
        Err(_) => None,
    }
}

fn write_os_clipboard_text(text: &str) -> bool {
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
        let Ok(mut guard) = shared_clipboard().lock() else {
            continue;
        };
        if guard.is_none() {
            *guard = Clipboard::new().ok();
        }
        let Some(cb) = guard.as_mut() else {
            continue;
        };

        #[cfg(target_os = "linux")]
        {
            use arboard::{LinuxClipboardKind, SetExtLinux};
            // 同时写入 Linux 标准 CLIPBOARD (Ctrl+V / Ctrl+Shift+V) 与 PRIMARY (鼠标中键 / Shift+Insert)
            let ok_clip = cb
                .set()
                .clipboard(LinuxClipboardKind::Clipboard)
                .text(text.to_string())
                .is_ok();
            let _ = cb
                .set()
                .clipboard(LinuxClipboardKind::Primary)
                .text(text.to_string());
            if ok_clip {
                return true;
            }
        }

        #[cfg(not(target_os = "linux"))]
        {
            if cb.set_text(text.to_string()).is_ok() {
                return true;
            }
        }

        // 若句柄异常失效，重置后重试
        *guard = None;
    }
    false
}

#[derive(Clone)]
pub struct ClipboardBridge {
    last_hash: Arc<AtomicU64>,
    enabled: Arc<AtomicBool>,
}

impl ClipboardBridge {
    /// `sync_existing_on_connect`:
    /// - 控制端设为 `true`：刚连上远端时主动将本机已复制的文本同步过去（支持“先复制、后连远控直接粘贴”）；
    /// - 被控端设为 `false`：初始化时记录被控端已有剪贴板哈希，防止刚连上就把被控端旧内容反向冲掉控制端。
    pub fn new(initial_enabled: bool, sync_existing_on_connect: bool) -> Self {
        let init_hash = if sync_existing_on_connect {
            0
        } else {
            read_os_clipboard_text()
                .filter(|t| !t.is_empty() && t.len() <= MAX_CLIPBOARD_TEXT_LEN)
                .map(|t| xxh3_64(t.as_bytes()))
                .unwrap_or(0)
        };

        Self {
            last_hash: Arc::new(AtomicU64::new(init_hash)),
            enabled: Arc::new(AtomicBool::new(initial_enabled)),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    /// 当控制端窗口重新获得焦点时立即读取并生成推送消息（零轮询等待，支持重复复制同一段文本强制重推）
    pub fn read_current_for_push(&self) -> Option<ControlMessage> {
        if !self.enabled.load(Ordering::SeqCst) {
            return None;
        }
        let text = read_os_clipboard_text()?;
        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_LEN {
            return None;
        }
        let h = xxh3_64(text.as_bytes());
        if h == 0 {
            return None;
        }
        self.last_hash.store(h, Ordering::SeqCst);
        Some(ControlMessage::ClipboardText {
            text,
            content_hash: h,
        })
    }

    /// 收到远端发来的剪贴板文本时写入本机剪贴板，并记录哈希防止回环发送
    pub fn apply_remote_text(&self, text: String, content_hash: u64) {
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_LEN {
            return;
        }
        let last_hash = self.last_hash.clone();
        last_hash.store(content_hash, Ordering::SeqCst);
        std::thread::spawn(move || {
            if write_os_clipboard_text(&text) {
                // 写入后再根据操作系统实际读回文本（例如换行符规范化差异）刷新一次哈希，彻底防止回环反弹
                if let Some(actual) = read_os_clipboard_text() {
                    let actual_hash = xxh3_64(actual.as_bytes());
                    if actual_hash != 0 {
                        last_hash.store(actual_hash, Ordering::SeqCst);
                    }
                }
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
            // 首次短延迟快速完成连接初态同步，之后以 250ms 低延迟轮询
            let mut first_tick = true;
            while !stop_flag.load(Ordering::Relaxed) {
                let wait_ms = if first_tick {
                    first_tick = false;
                    100
                } else {
                    250
                };
                std::thread::sleep(Duration::from_millis(wait_ms));
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                if !enabled.load(Ordering::Relaxed) {
                    continue;
                }
                if let Some(text) = read_os_clipboard_text() {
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
        });
    }
}
