/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::time::{Duration, Instant};

use draconium_host::{AutomationContext, AutomationJsValue, HostAutomation};

const SELF_TEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SelfTestKind {
    Scroll,
    Workspace,
    WorkspaceReload,
    Starter,
}

pub struct SelfTestRunner {
    kind: SelfTestKind,
    phase: usize,
    started_at: Instant,
    wait_until: Option<Instant>,
    scroll_samples: Vec<f64>,
    bench_summary: String,
}

impl HostAutomation for SelfTestRunner {
    fn tick(&mut self, ctx: &mut AutomationContext<'_>) {
        self.advance(ctx);
    }
}

impl SelfTestRunner {
    pub fn new(name: &str) -> Self {
        let kind = match name {
            "scroll" => SelfTestKind::Scroll,
            "workspace" => SelfTestKind::Workspace,
            "workspace-reload" => SelfTestKind::WorkspaceReload,
            "starter" => SelfTestKind::Starter,
            other => {
                eprintln!("Unknown --self-test mode: {other}");
                std::process::exit(2);
            }
        };
        Self {
            kind,
            phase: 0,
            started_at: Instant::now(),
            wait_until: None,
            scroll_samples: Vec::new(),
            bench_summary: String::new(),
        }
    }

    fn fail(&self, message: &str) -> ! {
        eprintln!("SELF_TEST_FAILED: {message}");
        std::process::exit(1);
    }

    fn start_eval(&mut self, ctx: &mut AutomationContext<'_>, script: &str) {
        ctx.start_eval(script);
    }

    fn take_eval(&mut self, ctx: &mut AutomationContext<'_>) -> Option<AutomationJsValue> {
        let result = ctx.take_eval()?;
        match result {
            Ok(value) => Some(value),
            Err(err) => self.fail(&format!("JS evaluation failed: {err}")),
        }
    }

    fn send_wheel(&self, ctx: &mut AutomationContext<'_>, x: f64, y: f64) {
        ctx.send_wheel_lines(x, y);
    }

    fn advance(&mut self, ctx: &mut AutomationContext<'_>) {
        let now = Instant::now();
        if now.duration_since(self.started_at) > SELF_TEST_TIMEOUT {
            self.fail(&format!("timed out at phase {}", self.phase));
        }
        if self.phase == 0 {
            if ctx.is_page_ready() {
                let deadline = now + Duration::from_millis(200);
                self.wait_until = Some(deadline);
                ctx.wake_at(deadline);
                self.phase = 1;
            }
            return;
        }
        if let Some(deadline) = self.wait_until {
            let wake_for_exit = self.kind == SelfTestKind::Workspace && ctx.is_exiting();
            if now < deadline && !wake_for_exit {
                ctx.wake_at(deadline);
                return;
            }
            self.wait_until = None;
        }
        match self.kind {
            SelfTestKind::Scroll => self.advance_scroll(ctx, now),
            SelfTestKind::Workspace => self.advance_workspace(ctx, now),
            SelfTestKind::WorkspaceReload => self.advance_workspace_reload(ctx),
            SelfTestKind::Starter => self.advance_starter(ctx, now),
        }
        if let Some(deadline) = self.wait_until {
            ctx.wake_at(deadline);
        }
    }

    fn advance_scroll(&mut self, ctx: &mut AutomationContext<'_>, now: Instant) {
        match self.phase {
            1 => {
                self.send_wheel(ctx, 0.0, -1.0);
                self.wait_until = Some(now + Duration::from_millis(600));
                self.phase = 2;
            }
            2 => {
                self.start_eval(ctx, "window.scrollY");
                self.phase = 3;
            }
            3 => {
                let Some(value) = self.take_eval(ctx) else {
                    return;
                };
                let AutomationJsValue::Number(y1) = value else {
                    self.fail(&format!("unexpected scrollY type: {value:?}"));
                };
                self.scroll_samples.push(y1);
                self.send_wheel(ctx, 0.0, -1.0);
                self.wait_until = Some(now + Duration::from_millis(20));
                self.phase = 4;
            }
            4 => {
                self.send_wheel(ctx, 0.0, -1.0);
                self.wait_until = Some(now + Duration::from_millis(600));
                self.phase = 5;
            }
            5 => {
                self.start_eval(ctx, "window.scrollY");
                self.phase = 6;
            }
            6 => {
                let Some(value) = self.take_eval(ctx) else {
                    return;
                };
                let AutomationJsValue::Number(y2) = value else {
                    self.fail(&format!("unexpected scrollY type: {value:?}"));
                };
                self.scroll_samples.push(y2);
                self.send_wheel(ctx, 0.0, 1.0);
                self.wait_until = Some(now + Duration::from_millis(600));
                self.phase = 7;
            }
            7 => {
                self.start_eval(ctx, "window.scrollY");
                self.phase = 8;
            }
            8 => {
                let Some(value) = self.take_eval(ctx) else {
                    return;
                };
                let AutomationJsValue::Number(y3) = value else {
                    self.fail(&format!("unexpected scrollY type: {value:?}"));
                };
                self.scroll_samples.push(y3);
                let [y1, y2, y3] = [
                    self.scroll_samples[0],
                    self.scroll_samples[1],
                    self.scroll_samples[2],
                ];
                if (y1 - 40.0).abs() < 0.01 && (y2 - 120.0).abs() < 0.01 && (y3 - 80.0).abs() < 0.01
                {
                    println!("SCROLL_SELF_TEST_OK y1={y1} y2={y2} y3={y3}");
                    ctx.request_exit();
                } else {
                    self.fail(&format!("scroll mismatch y1={y1} y2={y2} y3={y3}"));
                }
            }
            _ => {}
        }
    }

    fn advance_workspace(&mut self, ctx: &mut AutomationContext<'_>, now: Instant) {
        match self.phase {
            1 => {
                self.start_eval(
                    ctx,
                    "(() => { \
                        if (!window.Draconium || !Object.isFrozen(window.Draconium) || !Object.isFrozen(window.Draconium.clipboard) || !Object.isFrozen(window.Draconium.session) || !Object.isFrozen(window.Draconium.autostart)) { \
                            return 'BAD:preload bridge or namespaces not frozen'; \
                        } \
                        const deniedCmd = window.Draconium.invoke('echo', 'forbidden'); \
                        if (deniedCmd.ok) { return 'BAD:unauthorized app command allowed'; } \
                        const deniedProto = window.Draconium.protocolClient.register('dn-folio'); \
                        if (deniedProto.ok) { return 'BAD:protocolClient allowed when disabled'; } \
                        const forged = window.prompt('dn-window:close', ''); \
                        if (!String(forged).startsWith('err:')) { return 'BAD:forged prompt allowed'; } \
                        const forgedFile = window.Draconium.files.readText('dnfile-forged'); \
                        if (forgedFile.ok) { return 'BAD:forged file token allowed'; } \
                        const badExt = window.Draconium.window.openExternal('file:///C:/Windows/cmd.exe'); \
                        if (badExt.ok) { return 'BAD:file external URL allowed'; } \
                        const hideRes = window.Draconium.window.hide(); \
                        if (hideRes.ok) { return 'BAD:hide succeeded without tray'; } \
                        const themeRes = window.Draconium.window.getTheme(); \
                        if (!themeRes.ok || (themeRes.data !== 'dark' && themeRes.data !== 'light')) { return 'BAD:getTheme failed'; } \
                        const platRes = window.Draconium.window.getPlatform(); \
                        if (!platRes.ok || !platRes.data || typeof platRes.data.os !== 'string' || typeof platRes.data.nativeDialogs !== 'boolean' || typeof platRes.data.mediaGstreamer !== 'boolean') { return 'BAD:getPlatform failed'; } \
                        const maxRes = window.Draconium.window.isMaximized(); \
                        if (!maxRes.ok) { return 'BAD:isMaximized failed'; } \
                        const titleRes = window.Draconium.window.setTitle('Draconium Folio Self-Test'); \
                        if (!titleRes.ok) { return 'BAD:setTitle failed'; } \
                        const boundsRes = window.Draconium.window.getBounds(); \
                        if (!boundsRes.ok || typeof boundsRes.data.width !== 'number' || boundsRes.data.width <= 0 || typeof boundsRes.data.fullscreen !== 'boolean') { return 'BAD:getBounds failed'; } \
                        const fullscreenRes = window.Draconium.window.isFullscreen(); \
                        if (!fullscreenRes.ok || (fullscreenRes.data !== 'true' && fullscreenRes.data !== 'false')) { return 'BAD:isFullscreen failed'; } \
                        const canBackRes = window.Draconium.window.canGoBack(); \
                        const canForwardRes = window.Draconium.window.canGoForward(); \
                        if (!canBackRes.ok || !canForwardRes.ok) { return 'BAD:history state failed'; } \
                        const zIn = window.Draconium.window.zoomIn(); \
                        const zReset = window.Draconium.window.zoomReset(); \
                        if (!zIn.ok || !zReset.ok) { return 'BAD:zoom failed'; } \
                        const pop = document.getElementById('export-popover'); \
                        if (!pop) { return 'BAD:export-popover missing'; } \
                        pop.showPopover(); \
                        const popOpened = pop.matches(':popover-open') && getComputedStyle(pop).display !== 'none'; \
                        pop.hidePopover(); \
                        if (!popOpened || pop.matches(':popover-open')) { return 'BAD:native popover failed'; } \
                        const noteItems = document.querySelectorAll('#note-list .note-item').length; \
                        if (noteItems < 3) { return 'BAD:expected 3 seeded notes, got ' + noteItems; } \
                        const area = document.getElementById('editor-textarea'); \
                        const title = document.getElementById('input-title'); \
                        title.value = 'Folio Verification'; \
                        title.dispatchEvent(new Event('input', { bubbles: true })); \
                        area.value = '# 日本語テスト\\n\\n2行目😀\\n\\n| prose\\n\\n>\\tquote\\n\\n| A |\\n| --- |\\n| B |'; \
                        area.dispatchEvent(new Event('input', { bubbles: true })); \
                        window.__draconiumAsyncList = null; \
                        window.Draconium.invokeAsync('list_notes', '{}').then(r => { window.__draconiumAsyncList = r; }); \
                        window.__folioBenchResult = null; \
                        if (typeof window.__folioRunBenchmark !== 'function') { return 'BAD:benchmark harness missing'; } \
                        window.__folioRunBenchmark(12).then(r => { window.__folioBenchResult = r; }); \
                        return 'STEP1:notes=' + noteItems; \
                    })()",
                );
                self.phase = 2;
            }
            2 => {
                let Some(value) = self.take_eval(ctx) else {
                    return;
                };
                let AutomationJsValue::String(summary) = value else {
                    self.fail(&format!("unexpected workspace phase 1: {value:?}"));
                };
                if !summary.starts_with("STEP1:") {
                    self.fail(&format!("workspace phase 1 failed: {summary}"));
                }
                self.wait_until = Some(now + Duration::from_millis(320));
                self.phase = 3;
            }
            3 => {
                self.start_eval(
                    ctx,
                    "(() => { \
                        if (!window.__folioBenchResult || !window.__draconiumAsyncList) { return 'PENDING'; } \
                        if (!window.__draconiumAsyncList.ok) { return 'BAD:invokeAsync failed'; } \
                        const preview = document.getElementById('preview-prose'); \
                        const previewH1 = preview.querySelector('h1'); \
                        if (!previewH1 || previewH1.textContent !== '日本語テスト') { return 'PENDING'; } \
                        const hasPipeParagraph = Array.from(preview.querySelectorAll('p')).some(p => p.textContent === '| prose'); \
                        if (!hasPipeParagraph || preview.querySelector('blockquote')?.textContent !== 'quote' || !preview.querySelector('table')) { \
                            return 'BAD:markdown paragraph, quote, or table missing'; \
                        } \
                        const r = window.__folioBenchResult; \
                        if (r.frames !== 12 || r.domNodes < 40) { return 'BAD_BENCH:' + JSON.stringify(r); } \
                        return 'OK:fps=' + r.fps + '|avg_ms=' + r.avgFrameMs + '|p95_ms=' + r.p95FrameMs + '|dom_nodes=' + r.domNodes; \
                    })()",
                );
                self.phase = 4;
            }
            4 => {
                let Some(value) = self.take_eval(ctx) else {
                    return;
                };
                let AutomationJsValue::String(summary) = value else {
                    self.fail(&format!("unexpected workspace phase 4: {value:?}"));
                };
                if summary == "PENDING" {
                    self.wait_until = Some(now + Duration::from_millis(120));
                    self.phase = 3;
                    return;
                }
                let Some(rest) = summary.strip_prefix("OK:") else {
                    self.fail(&format!("workspace benchmark failed: {summary}"));
                };
                self.bench_summary = rest.to_owned();
                ctx.request_close();
                self.phase = 5;
            }
            5 => {
                if ctx.is_exiting() {
                    println!("WORKSPACE_SELF_TEST_OK {}", self.bench_summary);
                    self.phase = 99;
                } else if !ctx.is_closing() {
                    self.fail("close was prevented during workspace flush");
                } else {
                    self.wait_until = Some(now + Duration::from_millis(20));
                }
            }
            _ => {}
        }
    }

    fn advance_workspace_reload(&mut self, ctx: &mut AutomationContext<'_>) {
        match self.phase {
            1 => {
                self.start_eval(
                    ctx,
                    "(() => { \
                        const t = document.getElementById('input-title').value; \
                        const v = document.getElementById('editor-textarea').value; \
                        return (t === 'Folio Verification' && v.includes('日本語テスト') && v.includes('2行目😀')) \
                            ? 'OK:' + t \
                            : 'BAD:' + JSON.stringify({ t, v }); \
                    })()",
                );
                self.phase = 2;
            }
            2 => {
                let Some(value) = self.take_eval(ctx) else {
                    return;
                };
                let AutomationJsValue::String(res) = value else {
                    self.fail(&format!("unexpected workspace-reload value: {value:?}"));
                };
                if let Some(rest) = res.strip_prefix("OK:") {
                    println!("WORKSPACE_RELOAD_SELF_TEST_OK {rest}");
                    self.phase = 99;
                    ctx.request_exit();
                } else {
                    self.fail(&format!("workspace-reload mismatch: {res}"));
                }
            }
            _ => {}
        }
    }

    fn advance_starter(&mut self, ctx: &mut AutomationContext<'_>, now: Instant) {
        match self.phase {
            1 => {
                self.start_eval(
                    ctx,
                    "(() => { \
                        const input = document.getElementById('starter-input'); \
                        input.value = 'Hello 日本😀'; \
                        document.getElementById('btn-echo-sync').click(); \
                        const syncReply = document.getElementById('starter-reply').textContent; \
                        const denied = window.Draconium.invoke('save_note', '{}'); \
                        if (denied.ok) { return 'BAD:unauthorized command allowed'; } \
                        window.__starterAsyncDone = false; \
                        document.getElementById('btn-echo-async').click(); \
                        setTimeout(() => { window.__starterAsyncDone = true; }, 160); \
                        return syncReply.includes('Response #1 (9 chars)') ? 'STEP1:' + syncReply : 'BAD:' + syncReply; \
                    })()",
                );
                self.phase = 2;
            }
            2 => {
                let Some(value) = self.take_eval(ctx) else {
                    return;
                };
                let AutomationJsValue::String(summary) = value else {
                    self.fail(&format!("unexpected starter phase 1: {value:?}"));
                };
                if !summary.starts_with("STEP1:") {
                    self.fail(&format!("starter sync failed: {summary}"));
                }
                self.wait_until = Some(now + Duration::from_millis(200));
                self.phase = 3;
            }
            3 => {
                self.start_eval(ctx, "document.getElementById('starter-reply').textContent");
                self.phase = 4;
            }
            4 => {
                let Some(value) = self.take_eval(ctx) else {
                    return;
                };
                let AutomationJsValue::String(reply) = value else {
                    self.fail(&format!("unexpected starter phase 4: {value:?}"));
                };
                if reply.contains("Response #2 (9 chars)") {
                    println!("STARTER_SELF_TEST_OK {reply}");
                    self.phase = 99;
                    ctx.request_exit();
                } else {
                    self.fail(&format!("starter async mismatch: {reply}"));
                }
            }
            _ => {}
        }
    }
}
