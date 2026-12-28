// A local, in-memory web view. No URL, cookies, external input or network resources.
import AppKit
import QuartzCore
import WebKit

func record(_ s: String) {
    print(s)
    fflush(stdout)
}

final class TestPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
    override func sendEvent(_ event: NSEvent) {
        if event.type == .leftMouseDown { record("down") }
        super.sendEvent(event)
    }
}

@MainActor
final class BrowserBoard: NSObject, WKScriptMessageHandler, WKNavigationDelegate {
    private let panel = TestPanel(contentRect: NSRect(x: 0, y: 0, width: 576, height: 268),
                                  styleMask: [.nonactivatingPanel, .borderless],
                                  backing: .buffered, defer: false)
    private var seed = UInt64(CommandLine.arguments[2])!
    private let named = CommandLine.arguments[1] == "label"
    private let surface = CommandLine.arguments.count > 4 && CommandLine.arguments[4] == "web-surface"
    private var total = 0
    private var selected = -1
    private var onset = 0.0
    private var start = 0.0
    private var cursor = NSEvent.mouseLocation
    private var page: WKWebView!

    func show() {
        if surface {
            panel.animationBehavior = .none
            panel.hasShadow = false
            panel.setContentSize(NSSize(width: 548, height: 548))
        }
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        config.userContentController.add(self, name: "board")
        page = WKWebView(frame: panel.contentView!.bounds, configuration: config)
        page.navigationDelegate = self
        panel.contentView = page
        panel.title = "Offline response test"
        let screen = NSScreen.screens[0].visibleFrame
        panel.setFrameOrigin(NSPoint(x: screen.maxX - panel.frame.width - 18, y: screen.minY + 24))
        panel.isFloatingPanel = false
        panel.hidesOnDeactivate = false
        panel.level = .normal
        panel.orderFrontRegardless()
        if surface {
            page.loadHTMLString(Self.surfaceHTML, baseURL: nil)
            return
        }
        // A static document. The browser posts only a trusted click and a draw counter.
        page.loadHTMLString("""
        <!doctype html><meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'">
        <title>Offline reaction test</title>
        <style>
        body {background:#1e1e1e; margin:18px 16px; display:grid; grid-template-columns:repeat(6,84px); gap:14px 8px}
        button {height:46px; border:0; border-radius:8px; background:#424242; color:white; font:14px system-ui}
        button.current {background:#08873b}
        </style>
        <body><script>
        const send = message => window.webkit.messageHandlers.board.postMessage(message);
        const buttons = Array.from({length:24}, (_,i) => {
          const b = document.createElement('button');
          b.textContent = 'Item ' + (i+1);
          b.onclick = e => { if (e.isTrusted) send(i); };
          document.body.append(b);
          return b;
        });
        function present(index, named, counter) {
          buttons.forEach((b,i) => {
            b.classList.toggle('current', i === index);
            if (named) b.textContent = i === index ? 'Target' : 'Other';
          });
          requestAnimationFrame(() => requestAnimationFrame(() => send('ready '+counter)));
        }
        </script></body>
        """, baseURL: nil)
    }

    // The native controller alone knows which cell to credit. JavaScript
    // reports the index derived from trusted browser events. Moving the cue
    // paints new pixels without updating the DOM or the accessible label.
    private static let surfaceHTML = """
    <!doctype html><meta charset="utf-8">
    <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'">
    <title>Offline reaction test</title>
    <style>
    body {background:#7a7a7a; margin:0}
    button {appearance:none; display:block; margin:2px; border:0; padding:0; background:transparent}
    canvas {display:block}
    </style>
    <button aria-label="Colour pad"><canvas width="544" height="544"></canvas></button>
    <script>
    const send = message => window.webkit.messageHandlers.board.postMessage(message);
    const pad = document.querySelector('canvas');
    const ctx = pad.getContext('2d', {alpha:false});
    function present(selected, named, counter) {
      ctx.fillStyle = '#7a7a7a';
      ctx.fillRect(0, 0, 544, 544);
      for (let i = 0; i < 256; i++) {
        ctx.fillStyle = i === selected ? '#3d99fa' : '#171c26';
        ctx.fillRect(i % 16 * 34 + 1, (15 - Math.floor(i / 16)) * 34 + 1, 32, 32);
      }
      requestAnimationFrame(() => requestAnimationFrame(() => send('ready ' + counter)));
    }
    function tile(event) {
      const r = pad.getBoundingClientRect();
      const x = event.clientX - r.left, y = event.clientY - r.top;
      if (!event.isTrusted || event.button !== 0 || x < 0 || y < 0 || x >= 544 || y >= 544 ||
          x % 34 < 1 || x % 34 >= 33 || y % 34 < 1 || y % 34 >= 33) return -1;
      return (15 - Math.floor(y / 34)) * 16 + Math.floor(x / 34);
    }
    let down = -1, up = -1;
    pad.onmousedown = e => { down = tile(e); up = -1; };
    pad.onmouseup = e => { up = tile(e); };
    pad.parentElement.onclick = e => {
      const hit = tile(e);
      send(down === hit && up === hit ? hit : -1);
      down = up = -1;
    };
    </script>
    """

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        DispatchQueue.main.asyncAfter(deadline: .now() + (surface ? 1.1 : 0.45)) { self.move() }
    }

    func move() {
        let previous = selected
        repeat {
            seed = seed &* 6364136223846793005 &+ 1
            selected = Int((seed >> 32) % (surface ? 256 : 24))
        } while previous == selected
        onset = CACurrentMediaTime()
        if total == 0 { start = onset; cursor = NSEvent.mouseLocation }
        page.evaluateJavaScript("present(\(selected),\(named),\(total))") { _, error in
            if error != nil { exit(3) }
        }
    }

    func userContentController(_ controller: WKUserContentController, didReceive msg: WKScriptMessage) {
        guard msg.frameInfo.isMainFrame else { exit(2) }
        if let ready = msg.body as? String, ready == "ready \(total)" {
            record(ready)
            return
        }
        let now = CACurrentMediaTime()
        guard let index = msg.body as? Int, index == selected else { record("miss"); return }
        let drift = NSEvent.mouseLocation == cursor ? 0 : 1
        record("hit \((now-onset)*1000) \((now-start)*1000) \(drift)")
        total += 1
        move()
    }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let board = BrowserBoard()
    board.show()
    Timer.scheduledTimer(withTimeInterval: Double(CommandLine.arguments[3])!, repeats: false) { _ in
        app.terminate(nil)
    }
    app.run()
}
