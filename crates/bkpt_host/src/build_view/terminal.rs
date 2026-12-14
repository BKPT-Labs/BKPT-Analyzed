// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl BuildView {
    pub(super) fn begin_build_terminal(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.begin_operation_terminal("BKPT build", window, cx);
    }

    pub(super) fn begin_operation_terminal(&mut self, title: &str, window: &Window, cx: &mut Context<Self>) {
        let terminal = self
            .build_terminal
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    ::terminal::TerminalBuilder::new_display_only(
                        ::terminal::terminal_settings::CursorShape::default(),
                        ::terminal::terminal_settings::AlternateScroll::On,
                        Some(10_000),
                        window.window_handle().window_id().as_u64(),
                        cx.background_executor(),
                        util::paths::PathStyle::local(),
                    )
                    .subscribe(cx)
                })
            })
            .clone();
        self.terminal_bytes = 0;
        terminal.update(cx, |terminal, cx| {
            if let Err(error) = terminal.replace_display_output(format!("{title}\r\n").as_bytes(), cx) {
                log::error!("Build terminal: {error:#}");
            }
        });
        cx.emit(BuildTerminal(terminal));
    }

    pub(super) fn stream_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(terminal) = &self.build_terminal else {
            return;
        };
        let Some(output) = &self.output else {
            return;
        };
        let Ok(buffer) = output.try_lock() else {
            return;
        };
        let start = buffer.dropped_bytes;
        let end = start + buffer.retained_bytes() as u64;
        if end <= self.terminal_bytes {
            return;
        }
        let missed = self.terminal_bytes < start;
        let skip = self.terminal_bytes.saturating_sub(start) as usize;
        let mut skip = skip;
        let mut bytes = Vec::with_capacity(64 * 1024);
        for chunk in buffer.chunks() {
            if skip >= chunk.bytes.len() {
                skip -= chunk.bytes.len();
                continue;
            }
            let remaining = (64 * 1024 - bytes.len()).min(chunk.bytes.len() - skip);
            bytes.extend_from_slice(&chunk.bytes[skip..skip + remaining]);
            skip = 0;
            if bytes.len() == 64 * 1024 {
                break;
            }
        }
        self.terminal_bytes = self.terminal_bytes.max(start) + bytes.len() as u64;
        drop(buffer);
        terminal.update(cx, |terminal, cx| {
            if missed {
                terminal.write_output(
                    b"\r\n[Some build output exceeded the retention limit.]\r\n",
                    cx,
                );
            }
            terminal.write_output(&bytes, cx);
        });
    }

    pub(super) fn finish_build_terminal(&mut self, cx: &mut Context<Self>) {
        for _ in 0..16 {
            let before = self.terminal_bytes;
            self.stream_terminal(cx);
            if self.terminal_bytes == before {
                break;
            }
        }
        if let Some(terminal) = &self.build_terminal {
            let status = self.error.as_deref().unwrap_or_else(|| {
                if self.cancel.load(Ordering::Acquire) {
                    "Cancelled"
                } else {
                    "Complete"
                }
            });
            terminal.update(cx, |terminal, cx| {
                terminal.write_output(format!("\r\n{status}\r\n").as_bytes(), cx)
            });
        }
    }
}
