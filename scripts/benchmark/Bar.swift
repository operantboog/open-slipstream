// Drive only our ephemeral loopback engine through its bundled command bar.
// No access to the user's web browser, stored preferences or keyboard.
import AppKit
import WebKit

final class TestHost: NSPanel {
    override var canBecomeMain: Bool { false }
    override var canBecomeKey: Bool { false }
}

@MainActor
final class Bar: NSObject, WKScriptMessageHandler, WKNavigationDelegate {
    let target: String
    let url: URL
    var view: WKWebView!
    let panel = TestHost(contentRect:NSRect(x:0,y:0,width:600,height:180),
                         styleMask:[.titled,.nonactivatingPanel],backing:.buffered,defer:false)
    var booted = false
    var pending = false

    init(port: UInt16, target: String) {
        self.target = target
        self.url = URL(string: "http://127.0.0.1:\(port)/?native=1&mode=bar")!
    }

    func boot() {
        let c = WKWebViewConfiguration()
        c.websiteDataStore = .nonPersistent()
        c.preferences.javaScriptCanOpenWindowsAutomatically = false
        if #available(macOS 14.0, *) { c.preferences.inactiveSchedulingPolicy = .none }
        c.userContentController.add(self, name: "receipt")
        c.userContentController.add(self, name: "slipstreamWindow")
        // Only isolated browsing preferences. Never open the desktop app picker.
        let observer = """
        (function () {
          const target = '\(target)';
          const submit = m => window.webkit.messageHandlers.receipt.postMessage(m);
          localStorage.setItem('slipstream_mode', 'background');
          localStorage.setItem('slipstream_target', target);
          const send = window.fetch.bind(window);
          let awaiting = null, requested = false, started = 0;
          const byId = id => document.getElementById(id);
          const fail = () => { submit('invalid'); throw new Error('test guard'); };
          // Never forward error strings, titles or the model's response text.
          function refusal(data) {
            const error = typeof data.error === 'string' ? data.error.toLowerCase() : '';
            for (const [part, code] of [
              ['secure input is active','secure-input-active'],
              ['screen recording permission','screen-permission'],
              ['could not capture the window','capture-unavailable'],
              ['contains a protected field','protected-field'],
              ['could not read the window controls','accessibility-unavailable'],
              ['one safe, enabled button','visual-unverified'],
              ['accessibility','accessibility-unavailable'],
              ['changed','target-changed'], ['cancelled','cancelled']
            ]) if (error.includes(part)) return code;
            if (data.needs_permission) return 'permission';
            const text = typeof data.summary === 'string' ? data.summary : '';
            if (text.startsWith('Confirmation required')) return 'confirmation';
            if (text === 'Stopped: Paused · That action had no visible effect.') return 'unchanged';
            if (text.startsWith('Stopped')) return 'halted';
            return 'unclassified';
          }
          window.fetch = async (url, init) => {
            if (typeof url !== 'string' || !url.startsWith('/api/') || new URL(url,location.href).origin !== location.origin) return fail();
            // Keep all unrelated app identities out of this fixture.
            if (url === '/api/system/windows') return new Response(JSON.stringify({apps:[target]}));
            if (url !== '/api/execute') {
              if (init?.method && init.method !== 'GET') return fail();
              if (!['/api/credentials/status','/api/thread','/api/missions/status','/api/execution/status'].includes(url)) return new Response('{}',{status:404});
              return send(url,init);
            }
            if (!awaiting || requested || init?.method !== 'POST') return fail();
            const body = JSON.parse(init.body);
            if (body.mode !== 'background' || body.prompt !== awaiting || body.target !== target) return fail();
            requested = true;
            const sent = performance.now();
            const r = await send(url,init);
            const received = performance.now();
            const json = r.json.bind(r);
            r.json = async () => {
              const data = await json();
              const parsed = performance.now();
              const route = data.gear_used;
              const live = data.executed_live === true;
              if (live && (!r.ok || !['Gear 1 · Exact control','Gear 1 · Visual button','Gear 1 · Visual button (rechecked)'].includes(route))) return fail();
              if (!live && (r.ok ? data.executed_live !== false : typeof data.error !== 'string')) return fail();
              const run = byId('bar-run-btn');
              if (run.textContent !== '...') return fail();
              const done = new MutationObserver(() => {
                if (run.textContent !== 'Run') return;
                done.disconnect();
                const complete = performance.now();
                awaiting = null;
                requested = false;
                if (!live) {
                  submit(JSON.stringify({status:r.status,executed_live:false,refusal:refusal(data)}));
                  return;
                }
                submit(JSON.stringify({status:r.status,executed_live:true,
                  gear_used:route,elapsed_ms:data.elapsed_ms,
                  telemetry:{bar_submit_ms:sent-started,bar_request_ms:received-sent,
                    bar_parse_ms:parsed-received,bar_completed_ms:complete-parsed}}));
              });
              done.observe(run,{childList:true,characterData:true,subtree:true});
              return data;
            };
            return r;
          };
          window.submitBenchmark = p => {
            if (awaiting || requested || !['Click the blue square','Click Target'].includes(p) ||
                byId('bar-target-btn').textContent !== target ||
                byId('bar-run-btn').textContent !== 'Run') return fail();
            started = performance.now();
            awaiting = p;
            const field = byId('bar-input');
            field.value = p;
            field.dispatchEvent(new Event('input',{bubbles:true}));
            byId('bar-run-btn').click();
            if (!requested) return fail();
          };
        })();
        """
        c.userContentController.addUserScript(WKUserScript(source: observer,
            injectionTime: .atDocumentStart, forMainFrameOnly: true))
        guard let area = NSScreen.screens.first?.visibleFrame, area.height >= 530, area.width >= 635 else { exit(11) }
        guard area.width >= 1200 else { exit(14) }
        panel.setFrameOrigin(NSPoint(x:area.maxX - 1190, y:area.minY + 24))
        panel.title = "Slipstream timing test · No input needed"
        panel.hidesOnDeactivate = false
        panel.ignoresMouseEvents = true
        panel.isFloatingPanel = false
        panel.level = .normal
        view = WKWebView(frame:panel.contentView!.bounds,configuration:c)
        view.navigationDelegate = self
        panel.contentView = view
        panel.orderFrontRegardless()
        view.load(URLRequest(url:url))
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        guard action.request.url == url, action.targetFrame?.isMainFrame == true else {
            decisionHandler(.cancel)
            exit(2)
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard !booted else { exit(3) }
        booted = true
        waitForLocalModel(until: ProcessInfo.processInfo.systemUptime + 6)
    }

    // Page load can beat the app's initial settings request. Start the board
    // only after the normal Run guard has confirmed the fixture's local route.
    // No command, warm-up click or model probe is sent here.
    private func waitForLocalModel(until deadline: TimeInterval) {
        let state = """
          document.getElementById('bar-target-btn')?.textContent === '\(target)' &&
          !!document.getElementById('bar-input') &&
          document.getElementById('status-label')?.textContent === 'Local'
        """
        view.evaluateJavaScript(state) { value, error in
            guard error == nil, let ready = value as? Bool else { exit(4) }
            guard ready else {
                guard ProcessInfo.processInfo.systemUptime < deadline else { exit(4) }
                DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(25)) {
                    self.waitForLocalModel(until: deadline)
                }
                return
            }
            print("ready"); fflush(stdout)
            DispatchQueue.global(qos:.userInitiated).async {
                while let line = readLine() {
                    guard line == "visual" || line == "label" else { exit(5) }
                    DispatchQueue.main.async {
                        guard !self.pending else { exit(6) }
                        self.pending = true
                        let prompt = line == "label" ? "Click Target" : "Click the blue square"
                        self.view.evaluateJavaScript("window.submitBenchmark('\(prompt)')") { _, error in
                            if error != nil { exit(7) }
                        }
                    }
                }
                exit(0)
            }
        }
    }

    func userContentController(_ controller: WKUserContentController, didReceive m: WKScriptMessage) {
        guard m.frameInfo.isMainFrame, m.frameInfo.request.url == url else { exit(8) }
        guard m.name == "receipt" else { return }
        guard pending, let text = m.body as? String, text.hasPrefix("{"), !text.contains("\n") else { exit(9) }
        if !panel.occlusionState.contains(.visible) { exit(12) }
        pending = false
        print(text); fflush(stdout)
    }
}

MainActor.assumeIsolated {
    let args = CommandLine.arguments
    guard args.count == 3, let port = UInt16(args[1]), port > 0,
          args[2].range(of:"^Cue[0-9a-f]{10}$", options:.regularExpression) != nil else { exit(1) }
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let bar = Bar(port:port, target:args[2])
    bar.boot()
    Timer.scheduledTimer(withTimeInterval:120,repeats:false) { _ in exit(10) }
    app.run()
}
