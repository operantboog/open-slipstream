// Synthetic, inactive targets for typing_check.py. Only the test process
// observes its own keystrokes. It never prints text, app names or positions.
import AppKit
import Carbon.HIToolbox
import WebKit

private func report(_ line: String) {
    print(line)
    fflush(stdout)
}

private func stop(_ reason: String) -> Never {
    report("stop \(reason)")
    exit(1)
}

private final class InactivePanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

private final class TestField: NSTextView {
    var scenario = ""
    private(set) var keyDowns = 0

    override func keyDown(with event: NSEvent) {
        keyDowns += 1
        if scenario == "drop" || (scenario == "dropafter" && !string.isEmpty) { return }
        super.keyDown(with: event)
    }

    override func insertText(_ input: Any, replacementRange: NSRange) {
        if scenario == "transform" {
            let plain = (input as? NSAttributedString)?.string ?? (input as? String ?? "")
            super.insertText(plain.uppercased(), replacementRange: replacementRange)
        } else {
            super.insertText(input, replacementRange: replacementRange)
        }
    }
}

@MainActor
private final class Board: NSObject, NSTextViewDelegate, NSTextFieldDelegate,
                           WKNavigationDelegate, WKScriptMessageHandler {
    private let scenario = CommandLine.arguments[1]
    private let expected = CommandLine.arguments[2]
    private let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
    private let pointer = NSEvent.mouseLocation
    private let window: NSWindow = {
        let rect = NSRect(x: 0, y: 0, width: 288, height: 88)
        if CommandLine.arguments[1] == "panel" {
            let panel = InactivePanel(contentRect: rect, styleMask: [.borderless, .nonactivatingPanel],
                                      backing: .buffered, defer: false)
            panel.isFloatingPanel = false
            return panel
        }
        return NSWindow(contentRect: rect, styleMask: .titled, backing: .buffered, defer: false)
    }()
    private let field = TestField(frame: NSRect(x: 14, y: 14, width: 260, height: 40))
    private let alternate = NSTextView(frame: NSRect(x: 14, y: 1, width: 260, height: 20))
    private let line = NSTextField(frame: NSRect(x: 14, y: 14, width: 260, height: 32))
    private var page: WKWebView?
    private var monitor: Any?
    private var keys = 0
    private var edits = 0
    private var sent = ""
    private var armed = false
    private var unexpected = false

    private func check(permissions: Bool = false) {
        guard !IsSecureEventInputEnabled() else { stop("secure_input") }
        if permissions && !(AXIsProcessTrusted() && CGPreflightPostEventAccess()) { stop("permission") }
        guard front != nil, NSWorkspace.shared.frontmostApplication?.processIdentifier == front,
              !NSApp.isActive, !window.isKeyWindow, !window.isMainWindow else { stop("foreground") }
        guard pointer == NSEvent.mouseLocation else { stop("pointer") }
    }

    func start() {
        check(permissions: true)
        guard let screen = NSScreen.screens.first?.visibleFrame else { stop("screen") }
        window.setFrameOrigin(NSPoint(x: screen.maxX - 303, y: screen.minY + 15))
        window.title = "Slipstream typing test"
        window.hidesOnDeactivate = false
        window.animationBehavior = .none
        window.ignoresMouseEvents = true
        let title = NSTextField(labelWithString: "Slipstream   ·   Local typing test")
        title.frame = NSRect(x: 14, y: 57, width: 260, height: 18)
        window.contentView?.addSubview(title)
        if scenario == "web" {
            let config = WKWebViewConfiguration()
            config.websiteDataStore = .nonPersistent()
            config.preferences.javaScriptCanOpenWindowsAutomatically = false
            config.userContentController.add(self, name: "receipt")
            let web = WKWebView(frame: field.frame, configuration: config)
            web.navigationDelegate = self
            window.contentView?.addSubview(web)
            page = web
        } else if scenario == "field" {
            line.delegate = self
            line.setAccessibilityLabel("Test entry")
            window.contentView?.addSubview(line)
        } else {
            field.scenario = scenario
            field.isEditable = scenario != "readonly"
            field.isSelectable = true
            field.isRichText = false
            field.isAutomaticQuoteSubstitutionEnabled = false
            field.isAutomaticDashSubstitutionEnabled = false
            field.isAutomaticSpellingCorrectionEnabled = false
            field.isAutomaticTextReplacementEnabled = false
            field.isContinuousSpellCheckingEnabled = false
            field.isAutomaticLinkDetectionEnabled = false
            field.isGrammarCheckingEnabled = false
            let labels = ["challenge": "Complete the security check", "verification": "Verification code"]
            field.setAccessibilityLabel(labels[scenario] ?? "Test entry")
            if scenario == "replace" { field.string = "LplaceholderR" }
            if scenario == "switch" {
                field.frame = NSRect(x: 14, y: 28, width: 260, height: 26)
                alternate.delegate = self
                alternate.setAccessibilityLabel("Different destination")
                window.contentView?.addSubview(alternate)
            }
            field.delegate = self
            window.contentView?.addSubview(field)
        }
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            guard self.armed, event.windowNumber == self.window.windowNumber else { stop("routing") }
            self.keys += 1
            let characters = event.characters ?? ""
            if characters.isEmpty { self.unexpected = true }
            self.sent += characters
            if !self.expected.utf16.starts(with: self.sent.utf16) { self.unexpected = true }
            return event
        }
        window.orderFrontRegardless()
        window.display()
        Timer.scheduledTimer(withTimeInterval: 0.075, repeats: true) { _ in
            MainActor.assumeIsolated { self.check() }
        }
        if let page {
            page.loadHTMLString("""
            <!doctype html><meta charset="utf-8">
            <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'">
            <input id="q" aria-label="Test entry" spellcheck="false" autocomplete="off" autocorrect="off">
            <script>q.oninput=e=>{if(e.isTrusted)window.webkit.messageHandlers.receipt.postMessage(q.value)}</script>
            """, baseURL: nil)
        } else {
            if scenario == "field" {
                guard window.makeFirstResponder(line), line.currentEditor() != nil else { stop("responder") }
            } else {
                guard window.makeFirstResponder(field), window.firstResponder === field else { stop("responder") }
            }
            ready()
        }
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard window.makeFirstResponder(webView) else { stop("responder") }
        webView.evaluateJavaScript("q.focus(); document.activeElement===q") { result, _ in
            guard result as? Bool == true else { stop("responder") }
            self.ready()
        }
    }

    private func ready() {
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.45) {
            self.check()
            guard self.window.isVisible, self.window.windowNumber > 0 else { stop("window") }
            report("ready \(getpid())")
        }
    }

    func arm() {
        check(permissions: true)
        guard !armed, window.isVisible, keys == 0, edits == 0 else { stop("activity") }
        if scenario == "replace" {
            let range = NSRange(location: 1, length: 11)
            field.setSelectedRange(range)
            guard field.selectedRange() == range else { stop("selection") }
        }
        armed = true
        report("armed")
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame, let text = message.body as? String else { stop("web") }
        changed(text)
    }

    func controlTextDidChange(_ notification: Notification) { changed(line.stringValue) }

    func textDidChange(_ notification: Notification) {
        guard notification.object as? NSTextView === field else { stop("wrong_field") }
        if scenario == "relabel" { field.setAccessibilityLabel("Verification code") }
        if scenario == "switch", !window.makeFirstResponder(alternate) { stop("responder") }
        changed(field.string)
    }

    private func content(_ text: String) -> String {
        if scenario == "replace" { return "L\(text)R" }
        if scenario == "transform" { return text.uppercased() }
        return text
    }

    private func changed(_ value: String) {
        check()
        edits += 1
        if !value.utf16.elementsEqual(content(sent).utf16) { unexpected = true }
    }

    func finish() {
        if let page {
            page.evaluateJavaScript("q.value") { value, _ in
                guard let text = value as? String else { stop("web") }
                self.receipt(text)
            }
        } else {
            receipt(scenario == "field" ? line.stringValue : field.string)
        }
    }

    private func receipt(_ value: String) {
        check(permissions: true)
        guard armed, alternate.string.isEmpty else { stop("wrong_field") }
        if scenario != "field" && scenario != "web" && keys != field.keyDowns { unexpected = true }
        // The first 15 UTF-16 units stop before a surrogate pair.
        let state: String
        if unexpected { state = "unexpected" }
        else if value.isEmpty { state = "empty" }
        else if value.utf16.elementsEqual(content(expected).utf16) {
            state = scenario == "transform" ? "rewritten" : "exact"
        } else if value.utf16.elementsEqual(expected.utf16.prefix(15)) { state = "prefix" }
        else { state = "unexpected" }
        report("receipt \(keys) \(edits) \(state)")
        NSApp.terminate(nil)
    }
}

MainActor.assumeIsolated {
    guard CommandLine.arguments.count == 3 else { stop("arguments") }
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let board = Board()
    board.start()
    DispatchQueue.global(qos: .utility).async {
        guard readLine() == "arm" else { exit(1) }
        DispatchQueue.main.async { board.arm() }
        guard readLine() == "finish" else { exit(1) }
        DispatchQueue.main.async { board.finish() }
    }
    Timer.scheduledTimer(withTimeInterval: 40, repeats: false) { _ in stop("timeout") }
    app.run()
}
