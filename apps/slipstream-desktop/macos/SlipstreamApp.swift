import AppKit
import Foundation
import WebKit

/// Custom NSWindow that remains key/focusable even when compressed into a borderless
/// floating Spotlight-style Typing Command Bar or Voice Pill.
final class SlipstreamWindow: NSWindow {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}

final class WindowBridge: NSObject, WKScriptMessageHandler, WKNavigationDelegate, WKUIDelegate {
    weak var controller: AppDelegate?

    init(controller: AppDelegate) {
        self.controller = controller
    }

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage
    ) {
        guard message.name == "slipstreamWindow",
              let dict = message.body as? [String: Any] else { return }

        if let action = dict["action"] as? String {
            DispatchQueue.main.async { [weak self] in
                switch action {
                case "beginDrag":
                    self?.controller?.beginInteractiveWindowDrag()
                case "resetPosition":
                    self?.controller?.resetFloatingWindowPosition()
                default:
                    break
                }
            }
            return
        }

        if let mode = dict["mode"] as? String {
            let hasToast = (dict["hasToast"] as? Bool) ?? false
            let barHeight: CGFloat? = (dict["barHeight"] as? NSNumber).map { CGFloat(truncating: $0) }
            DispatchQueue.main.async { [weak self] in
                self?.controller?.applyWindowMode(mode, hasToast: hasToast, barHeight: barHeight, animate: true)
            }
        }
    }

    // Open external OAuth sign-in links in the user's default system browser
    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if let url = navigationAction.request.url {
            NSWorkspace.shared.open(url)
        }
        return nil
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    var window: SlipstreamWindow!
    var webView: WKWebView!
    var bridge: WindowBridge!
    var engineProcess: Process?
    var baseUrl: String = ""
    var initialMode: String = "full"
    var currentMode: String = ""
    var currentModeKind: String = ""
    var savedBarTopLeft: NSPoint?
    var savedPillTopLeft: NSPoint?
    var defaultsStore: UserDefaults = .standard
    var headlessSelfTest: Bool = false
    var simulatedMouseLocation: NSPoint?
    var simulatedButtonsMask: Int?
    var activeDragSession: (startMouse: NSPoint, startOrigin: NSPoint, kind: String)?
    var localDragMonitor: Any?
    var globalDragMonitor: Any?

    static let barXKey = "SlipstreamBarTopLeftX"
    static let barYKey = "SlipstreamBarTopLeftY"
    static let pillXKey = "SlipstreamPillTopLeftX"
    static let pillYKey = "SlipstreamPillTopLeftY"

    func applicationDidFinishLaunching(_ notification: Notification) {
        let myPid = ProcessInfo.processInfo.processIdentifier
        let running = NSRunningApplication.runningApplications(withBundleIdentifier: "dev.slipstream.app")
        if let existing = running.first(where: { $0.processIdentifier != myPid }) {
            existing.activate()
            NSApp.terminate(nil)
            return
        }

        parseArguments()
        loadSavedFloatingPositions()
        setupMenuBar()

        if baseUrl.isEmpty {
            startEmbeddedEngineAndLaunch()
        } else {
            createAndShowWindow(targetUrl: baseUrl)
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        return true
    }

    func applicationWillTerminate(_ notification: Notification) {
        endInteractiveWindowDrag()
        if let proc = engineProcess, proc.isRunning {
            proc.terminate()
        }
    }

    func loadSavedFloatingPositions() {
        let d = defaultsStore
        if d.object(forKey: Self.barXKey) != nil && d.object(forKey: Self.barYKey) != nil {
            savedBarTopLeft = NSPoint(x: d.double(forKey: Self.barXKey), y: d.double(forKey: Self.barYKey))
        }
        if d.object(forKey: Self.pillXKey) != nil && d.object(forKey: Self.pillYKey) != nil {
            savedPillTopLeft = NSPoint(x: d.double(forKey: Self.pillXKey), y: d.double(forKey: Self.pillYKey))
        }
    }

    func persistFloatingPosition(mode: String, topLeft: NSPoint) {
        let d = defaultsStore
        if mode == "bar" {
            savedBarTopLeft = topLeft
            d.set(Double(topLeft.x), forKey: Self.barXKey)
            d.set(Double(topLeft.y), forKey: Self.barYKey)
        } else if mode == "pill" {
            savedPillTopLeft = topLeft
            d.set(Double(topLeft.x), forKey: Self.pillXKey)
            d.set(Double(topLeft.y), forKey: Self.pillYKey)
        }
    }

    private func visibleFrameContaining(point: NSPoint, fallback: NSRect) -> NSRect {
        for scr in NSScreen.screens {
            if scr.frame.insetBy(dx: -80, dy: -80).contains(point) {
                return scr.visibleFrame
            }
        }
        return fallback
    }

    private func floatingScreenFrame(for window: NSWindow) -> NSRect {
        let fallback = NSRect(x: 0, y: 0, width: 1440, height: 900)
        if headlessSelfTest { return fallback }
        return (window.screen ?? NSScreen.main ?? NSScreen.screens.first)?.visibleFrame ?? fallback
    }

    func clampedOriginForFloatingWindow(
        topLeft: NSPoint?,
        width: CGFloat,
        height: CGFloat,
        defaultX: CGFloat,
        defaultY: CGFloat,
        fallbackScreen: NSRect,
        useLiveScreens: Bool = true
    ) -> NSPoint {
        guard let anchor = topLeft else {
            return NSPoint(x: defaultX, y: defaultY)
        }
        let vf = useLiveScreens ? visibleFrameContaining(point: anchor, fallback: fallbackScreen) : fallbackScreen
        let minX = vf.minX - width + 96
        let maxX = vf.maxX - 96
        let clampedX = min(max(anchor.x, minX), maxX)
        let clampedTopY = min(max(anchor.y, vf.minY + min(height, 56) + 8), vf.maxY)
        let originY = max(vf.minY + 4, clampedTopY - height)
        return NSPoint(x: clampedX, y: originY)
    }

    private var currentPressedButtonsMask: Int {
        return simulatedButtonsMask ?? NSEvent.pressedMouseButtons
    }

    private var currentMouseScreenLocation: NSPoint {
        return simulatedMouseLocation ?? NSEvent.mouseLocation
    }

    func applyInteractiveDragSample() {
        guard let win = window, let session = activeDragSession else { return }
        if (currentPressedButtonsMask & 1) == 0 {
            endInteractiveWindowDrag()
            return
        }
        let nowMouse = currentMouseScreenLocation
        let nextOrigin = NSPoint(
            x: session.startOrigin.x + (nowMouse.x - session.startMouse.x),
            y: session.startOrigin.y + (nowMouse.y - session.startMouse.y)
        )
        win.setFrameOrigin(nextOrigin)
        let topLeft = NSPoint(x: win.frame.minX, y: win.frame.maxY)
        if session.kind == "bar" {
            savedBarTopLeft = topLeft
        } else if session.kind == "pill" {
            savedPillTopLeft = topLeft
        }
    }

    func beginInteractiveWindowDrag() {
        guard let win = window, (currentModeKind == "bar" || currentModeKind == "pill") else { return }
        guard (currentPressedButtonsMask & 1) != 0 else { return }
        endInteractiveWindowDrag()

        activeDragSession = (
            startMouse: currentMouseScreenLocation,
            startOrigin: win.frame.origin,
            kind: currentModeKind
        )

        localDragMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDragged, .leftMouseUp]) { [weak self] event in
            if event.type == .leftMouseUp {
                self?.endInteractiveWindowDrag()
            } else {
                self?.applyInteractiveDragSample()
            }
            return event
        }
        globalDragMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDragged, .leftMouseUp]) { [weak self] event in
            if event.type == .leftMouseUp {
                self?.endInteractiveWindowDrag()
            } else {
                self?.applyInteractiveDragSample()
            }
        }
    }

    func endInteractiveWindowDrag() {
        activeDragSession = nil
        if let m = localDragMonitor {
            NSEvent.removeMonitor(m)
            localDragMonitor = nil
        }
        if let m = globalDragMonitor {
            NSEvent.removeMonitor(m)
            globalDragMonitor = nil
        }
        if let win = window, (currentModeKind == "bar" || currentModeKind == "pill") {
            let fallbackVf = floatingScreenFrame(for: win)
            let rawTopLeft = NSPoint(x: win.frame.minX, y: win.frame.maxY)
            let w = win.frame.width
            let h = win.frame.height
            let defaultX = fallbackVf.midX - (w / 2.0)
            let defaultY = currentModeKind == "pill" ? (fallbackVf.minY + 32.0) : (fallbackVf.maxY - 96.0 - h)
            let clampedOrigin = clampedOriginForFloatingWindow(
                topLeft: rawTopLeft,
                width: w,
                height: h,
                defaultX: defaultX,
                defaultY: defaultY,
                fallbackScreen: fallbackVf,
                useLiveScreens: !headlessSelfTest && simulatedMouseLocation == nil
            )
            win.setFrameOrigin(clampedOrigin)
            let clampedTopLeft = NSPoint(x: win.frame.minX, y: win.frame.maxY)
            persistFloatingPosition(mode: currentModeKind, topLeft: clampedTopLeft)
        }
    }

    func clearSavedFloatingPosition(mode: String) {
        let d = defaultsStore
        if mode == "bar" {
            savedBarTopLeft = nil
            d.removeObject(forKey: Self.barXKey)
            d.removeObject(forKey: Self.barYKey)
        } else if mode == "pill" {
            savedPillTopLeft = nil
            d.removeObject(forKey: Self.pillXKey)
            d.removeObject(forKey: Self.pillYKey)
        }
    }

    func resetFloatingWindowPosition() {
        guard window != nil else { return }
        if currentModeKind == "bar" {
            clearSavedFloatingPosition(mode: "bar")
            currentMode = ""
            applyWindowMode("bar", hasToast: window.frame.height > 60, barHeight: window.frame.height, animate: true)
        } else if currentModeKind == "pill" {
            clearSavedFloatingPosition(mode: "pill")
            currentMode = ""
            applyWindowMode("pill", hasToast: false, barHeight: nil, animate: true)
        }
    }

    private func parseArguments() {
        let args = CommandLine.arguments
        var i = 1
        while i < args.count {
            if args[i] == "--url", i + 1 < args.count {
                baseUrl = args[i + 1]
                i += 2
            } else if args[i] == "--mode", i + 1 < args.count {
                initialMode = args[i + 1]
                i += 2
            } else {
                i += 1
            }
        }
    }

    private func startEmbeddedEngineAndLaunch() {
        let port = Int.random(in: 28400...38400)
        let bundleExecDir = URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent()
        let siblingEngine = bundleExecDir.appendingPathComponent("slipstream-engine")
        let envEngine = ProcessInfo.processInfo.environment["SLIPSTREAM_ENGINE_BIN"].map {
            URL(fileURLWithPath: $0)
        }
        let candidates = [siblingEngine, envEngine].compactMap { $0 }
        let engineUrl = candidates.first { FileManager.default.isExecutableFile(atPath: $0.path) }
            ?? siblingEngine

        let proc = Process()
        proc.executableURL = engineUrl
        proc.arguments = ["serve", "--port", "\(port)"]
        proc.standardOutput = Pipe()
        proc.standardError = Pipe()
        do {
            try proc.run()
            self.engineProcess = proc
        } catch {
            let alert = NSAlert()
            alert.messageText = "Slipstream engine binary not found"
            alert.informativeText = "Expected engine at \(engineUrl.path)"
            alert.runModal()
            NSApp.terminate(nil)
            return
        }

        let target = "http://127.0.0.1:\(port)/?native=1&mode=\(initialMode)"
        waitForLoopbackReady(port: port, attemptsLeft: 30) { [weak self] in
            self?.createAndShowWindow(targetUrl: target)
        }
    }

    private func waitForLoopbackReady(port: Int, attemptsLeft: Int, completion: @escaping () -> Void) {
        guard let url = URL(string: "http://127.0.0.1:\(port)/api/calibers") else {
            completion()
            return
        }
        let task = URLSession.shared.dataTask(with: url) { [weak self] _, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode == 200 {
                DispatchQueue.main.async { completion() }
            } else if attemptsLeft > 1 {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) {
                    self?.waitForLoopbackReady(port: port, attemptsLeft: attemptsLeft - 1, completion: completion)
                }
            } else {
                DispatchQueue.main.async { completion() }
            }
        }
        task.resume()
    }

    private func createAndShowWindow(targetUrl: String) {
        let contentController = WKUserContentController()
        bridge = WindowBridge(controller: self)
        contentController.add(bridge, name: "slipstreamWindow")

        let config = WKWebViewConfiguration()
        config.userContentController = contentController

        let initialRect = NSRect(x: 0, y: 0, width: 760, height: 640)
        window = SlipstreamWindow(
            contentRect: initialRect,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "Slipstream"
        window.delegate = self
        window.isReleasedWhenClosed = false
        window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]

        webView = WKWebView(frame: initialRect, configuration: config)
        webView.autoresizingMask = [.width, .height]
        webView.navigationDelegate = bridge
        webView.uiDelegate = bridge
        webView.setValue(false, forKey: "drawsBackground")

        window.contentView = webView
        applyWindowMode(initialMode, hasToast: false, animate: false)

        if let url = URL(string: targetUrl) {
            webView.load(URLRequest(url: url))
        }

        NSApp.setActivationPolicy(.regular)
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
    }

    func applyWindowMode(_ mode: String, hasToast: Bool = false, barHeight: CGFloat? = nil, animate: Bool) {
        guard window != nil else { return }
        let targetBarH: CGFloat = {
            if let custom = barHeight, custom >= 56 {
                return min(max(custom, 56), 340)
            }
            return hasToast ? 90 : 56
        }()
        let stateKey = "\(mode)-\(hasToast)-\(Int(targetBarH))"
        if stateKey == currentMode { return }
        let modeChanged = (mode != currentModeKind)
        currentMode = stateKey
        currentModeKind = mode

        let screenFrame = floatingScreenFrame(for: window)
        let useScreens = !headlessSelfTest
        let shouldAnimate = animate && !headlessSelfTest

        switch mode {
        case "bar":
            window.styleMask = [.borderless]
            window.isOpaque = false
            window.backgroundColor = .clear
            window.hasShadow = !headlessSelfTest
            window.level = .floating
            window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            window.isMovableByWindowBackground = true
            window.sharingType = .none // Legacy hint. Display capture filters Slipstream windows separately.
            let w: CGFloat = 600
            let h: CGFloat = targetBarH
            let defaultX = screenFrame.midX - (w / 2.0)
            let defaultY = screenFrame.maxY - h - 24
            let origin = clampedOriginForFloatingWindow(
                topLeft: savedBarTopLeft,
                width: w,
                height: h,
                defaultX: defaultX,
                defaultY: defaultY,
                fallbackScreen: screenFrame,
                useLiveScreens: useScreens
            )
            window.setFrame(NSRect(x: origin.x, y: origin.y, width: w, height: h), display: !headlessSelfTest, animate: shouldAnimate)

        case "pill":
            window.styleMask = [.borderless]
            window.isOpaque = false
            window.backgroundColor = .clear
            window.hasShadow = !headlessSelfTest
            window.level = .floating
            window.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
            window.isMovableByWindowBackground = true
            window.sharingType = .none // Legacy hint. Display capture filters Slipstream windows separately.
            let w: CGFloat = 276
            let h: CGFloat = 48
            let defaultX = screenFrame.midX - (w / 2.0)
            let defaultY = screenFrame.maxY - h - 20
            let origin = clampedOriginForFloatingWindow(
                topLeft: savedPillTopLeft,
                width: w,
                height: h,
                defaultX: defaultX,
                defaultY: defaultY,
                fallbackScreen: screenFrame,
                useLiveScreens: useScreens
            )
            window.setFrame(NSRect(x: origin.x, y: origin.y, width: w, height: h), display: !headlessSelfTest, animate: shouldAnimate)

        default:
            window.styleMask = [.titled, .closable, .miniaturizable, .resizable]
            window.title = "Slipstream"
            window.isOpaque = true
            window.backgroundColor = NSColor(calibratedRed: 0.98, green: 0.976, blue: 0.965, alpha: 1.0)
            window.hasShadow = !headlessSelfTest
            window.level = .normal
            window.isMovableByWindowBackground = false
            window.sharingType = .readOnly
            let w: CGFloat = min(760, screenFrame.width - 48)
            let h: CGFloat = min(640, screenFrame.height - 64)
            let x = screenFrame.midX - (w / 2.0)
            let y = screenFrame.midY - (h / 2.0)
            window.setFrame(NSRect(x: x, y: y, width: w, height: h), display: !headlessSelfTest, animate: shouldAnimate)
        }

        if headlessSelfTest {
            return
        }
        if modeChanged {
            window.makeKeyAndOrderFront(nil)
        }
        // When `modeChanged == false` (e.g. live mission status/toast height update),
        // NEVER call `orderFrontRegardless()` on a regular-policy NSWindow: doing so while
        // a target app (like Discord) is in a native macOS Fullscreen Space yanks macOS back
        // to Desktop 1! `setFrame` above updates the already-floating bar in place cleanly.
    }

    @objc private func menuFullWindow() {
        webView?.evaluateJavaScript("window.slipstreamSetWindowMode && window.slipstreamSetWindowMode('full');", completionHandler: nil)
    }

    @objc private func menuTypingBar() {
        webView?.evaluateJavaScript("window.slipstreamSetWindowMode && window.slipstreamSetWindowMode('bar');", completionHandler: nil)
    }

    @objc private func menuVoicePill() {
        webView?.evaluateJavaScript("window.slipstreamSetWindowMode && window.slipstreamSetWindowMode('pill');", completionHandler: nil)
    }

    private func setupMenuBar() {
        let mainMenu = NSMenu()

        // 1. Application Menu
        let appMenuItem = NSMenuItem()
        mainMenu.addItem(appMenuItem)
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "About Slipstream", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "")
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(withTitle: "Hide Slipstream", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(withTitle: "Quit Slipstream", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appMenuItem.submenu = appMenu

        // 2. Edit Menu (Enables native ⌘C / ⌘V / ⌘X / ⌘A inside WKWebView for API key pasting)
        let editMenuItem = NSMenuItem()
        mainMenu.addItem(editMenuItem)
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        editMenu.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "Z")
        editMenu.addItem(NSMenuItem.separator())
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editMenuItem.submenu = editMenu

        // 3. View / Window Mode Menu
        let viewMenuItem = NSMenuItem()
        mainMenu.addItem(viewMenuItem)
        let viewMenu = NSMenu(title: "Window")
        viewMenu.addItem(withTitle: "Full Workspace", action: #selector(menuFullWindow), keyEquivalent: "0")
        viewMenu.addItem(withTitle: "Floating Typing Bar", action: #selector(menuTypingBar), keyEquivalent: "\\")
        let pillItem = NSMenuItem(title: "Floating Voice Pill", action: #selector(menuVoicePill), keyEquivalent: "\\")
        pillItem.keyEquivalentModifierMask = [.command, .shift]
        viewMenu.addItem(pillItem)
        viewMenuItem.submenu = viewMenu

        NSApp.mainMenu = mainMenu
    }
}

func runMiniBarSelfTest() -> Int32 {
    let suiteName = "dev.slipstream.app.selftest.\(ProcessInfo.processInfo.processIdentifier)"
    guard let suite = UserDefaults(suiteName: suiteName) else {
        fputs("selftest failed: unable to allocate UserDefaults suite\n", stderr)
        return 1
    }
    defer {
        suite.removePersistentDomain(forName: suiteName)
    }

    let screen = NSRect(x: 0, y: 0, width: 1440, height: 900)
    let w: CGFloat = 600
    let defaultX = screen.midX - (w / 2.0) // 420
    let defaultY56 = screen.maxY - 56 - 24 // 820 (topLeft.y = 876)

    let d1 = AppDelegate()
    d1.defaultsStore = suite

    // 1. Default placement with nil savedBarTopLeft
    let initOrigin = d1.clampedOriginForFloatingWindow(
        topLeft: d1.savedBarTopLeft,
        width: w,
        height: 56,
        defaultX: defaultX,
        defaultY: defaultY56,
        fallbackScreen: screen,
        useLiveScreens: false
    )
    guard initOrigin.x == 420 && initOrigin.y == 820 else {
        fputs("selftest failed: unexpected initial origin \(initOrigin)\n", stderr)
        return 1
    }

    // 2. User drags bar by (+180, -200): origin (420, 820) -> (600, 620), topLeft -> (600, 676)
    let draggedTopLeft = NSPoint(x: 600, y: 676)
    d1.persistFloatingPosition(mode: "bar", topLeft: draggedTopLeft)

    // 3. Reload in a second AppDelegate instance to verify durable persistence
    let d2 = AppDelegate()
    d2.defaultsStore = suite
    d2.loadSavedFloatingPositions()
    guard let loaded = d2.savedBarTopLeft, loaded.x == 600, loaded.y == 676 else {
        fputs("selftest failed: persisted topLeft not reloaded: \(String(describing: d2.savedBarTopLeft))\n", stderr)
        return 1
    }

    // 4. Answer drawer expands barHeight 56 -> 230: MUST expand downward keeping maxY == 676 (origin.y == 446)!
    let expandedOrigin = d2.clampedOriginForFloatingWindow(
        topLeft: d2.savedBarTopLeft,
        width: w,
        height: 230,
        defaultX: defaultX,
        defaultY: screen.maxY - 230 - 24,
        fallbackScreen: screen,
        useLiveScreens: false
    )
    let expandedMaxY = expandedOrigin.y + 230
    guard expandedOrigin.x == 600 && expandedOrigin.y == 446 && expandedMaxY == 676 else {
        fputs("selftest failed: drawer expansion shifted topLeft (\(expandedOrigin), maxY=\(expandedMaxY))\n", stderr)
        return 1
    }

    // 5. Off-screen drag clamps so >=96 px horizontally and >=56 px vertically remain reachable
    let offscreenOrigin = d2.clampedOriginForFloatingWindow(
        topLeft: NSPoint(x: -900, y: 10),
        width: w,
        height: 56,
        defaultX: defaultX,
        defaultY: defaultY56,
        fallbackScreen: screen,
        useLiveScreens: false
    )
    guard offscreenOrigin.x == (-w + 96) && offscreenOrigin.y >= 4 else {
        fputs("selftest failed: offscreen clamp wrong: \(offscreenOrigin)\n", stderr)
        return 1
    }

    // 6. Double-click reset clears saved position and returns to default top-center
    d2.clearSavedFloatingPosition(mode: "bar")
    let resetOrigin = d2.clampedOriginForFloatingWindow(
        topLeft: d2.savedBarTopLeft,
        width: w,
        height: 56,
        defaultX: defaultX,
        defaultY: defaultY56,
        fallbackScreen: screen,
        useLiveScreens: false
    )
    guard d2.savedBarTopLeft == nil && resetOrigin.x == 420 && resetOrigin.y == 820 else {
        fputs("selftest failed: reset did not restore default origin: \(resetOrigin)\n", stderr)
        return 1
    }
    // 7. End-to-end headless WKWebView -> WindowBridge -> AppDelegate native drag & reset delivery:
    var publicDirPath: String? = nil
    let args = CommandLine.arguments
    var idx = 1
    while idx < args.count {
        if args[idx] == "--public-dir", idx + 1 < args.count {
            publicDirPath = args[idx + 1]
            idx += 2
        } else {
            idx += 1
        }
    }
    if publicDirPath == nil {
        let srcCandidate = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("public")
            .path
        if FileManager.default.fileExists(atPath: srcCandidate + "/index.html") {
            publicDirPath = srcCandidate
        }
    }
    if let pubDir = publicDirPath {
        let _ = NSApplication.shared
        NSApp.setActivationPolicy(.prohibited)

        let d3 = AppDelegate()
        d3.defaultsStore = suite
        d3.headlessSelfTest = true

        let contentController = WKUserContentController()
        let bridge = WindowBridge(controller: d3)
        contentController.add(bridge, name: "slipstreamWindow")
        let cfg = WKWebViewConfiguration()
        cfg.userContentController = contentController

        let rect = NSRect(x: 420, y: 820, width: 600, height: 56)
        let win = SlipstreamWindow(
            contentRect: rect,
            styleMask: [.borderless],
            backing: .buffered,
            defer: true
        )
        win.alphaValue = 0.0
        win.isReleasedWhenClosed = false
        let wv = WKWebView(frame: rect, configuration: cfg)
        win.contentView = wv
        d3.window = win
        d3.webView = wv
        d3.bridge = bridge
        d3.applyWindowMode("bar", hasToast: false, barHeight: 56, animate: false)

        let indexUrl = URL(fileURLWithPath: pubDir).appendingPathComponent("index.html")
        let appJsUrl = URL(fileURLWithPath: pubDir).appendingPathComponent("app.js")
        guard let rawHtml = try? String(contentsOf: indexUrl, encoding: .utf8),
              let rawJs = try? String(contentsOf: appJsUrl, encoding: .utf8) else {
            fputs("selftest failed: unable to read index.html / app.js from \(pubDir)\n", stderr)
            return 1
        }
        let inlinedHtml = rawHtml.replacingOccurrences(
            of: "<script src=\"/app.js\"></script>",
            with: "<script>\n\(rawJs)\n</script>"
        )
        wv.loadHTMLString(inlinedHtml, baseURL: URL(string: "http://127.0.0.1:28499/?native=1&mode=bar"))

        var jsReady = false
        let loadDeadline = Date().addingTimeInterval(4.0)
        while Date() < loadDeadline && !jsReady {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.02))
            wv.evaluateJavaScript("Boolean(window.slipstreamSetWindowMode && document.getElementById('bar-drag-grip') && document.getElementById('bar-input'))") { val, _ in
                if (val as? Bool) == true {
                    jsReady = true
                }
            }
        }
        guard jsReady else {
            fputs("selftest failed: WKWebView did not finish loading index.html + app.js\n", stderr)
            return 1
        }

        // 7a. Mousedown on `<input id="bar-input">` MUST NOT trigger `beginDrag` (`isInteractiveNoDrag`):
        d3.simulatedButtonsMask = 1
        d3.simulatedMouseLocation = NSPoint(x: 500, y: 850)
        var inputDone = false
        wv.evaluateJavaScript(
            "document.getElementById('bar-input').dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 })); true;"
        ) { _, _ in inputDone = true }
        let inputDeadline = Date().addingTimeInterval(1.0)
        while Date() < inputDeadline && !inputDone {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.03))
        guard d3.activeDragSession == nil else {
            fputs("selftest failed: mousedown inside #bar-input unexpectedly began window drag\n", stderr)
            return 1
        }

        // 7b. Mousedown on `#bar-drag-grip` MUST post `{ action: "beginDrag" }` -> WindowBridge -> AppDelegate:
        var gripDownDone = false
        wv.evaluateJavaScript(
            "document.getElementById('bar-drag-grip').dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0 })); true;"
        ) { _, _ in gripDownDone = true }
        let gripDeadline = Date().addingTimeInterval(1.0)
        while Date() < gripDeadline && (!gripDownDone || d3.activeDragSession == nil) {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        guard d3.activeDragSession != nil && d3.localDragMonitor != nil && d3.globalDragMonitor != nil else {
            fputs("selftest failed: mousedown on #bar-drag-grip did not register native local+global drag monitors\n", stderr)
            return 1
        }

        // Move mouse (+180, -200) and deliver REAL AppKit `NSEvent` `.leftMouseDragged` + `.leftMouseUp`
        // through `NSApp.postEvent` -> `NSApp.nextEvent` -> `NSEvent.addLocalMonitorForEvents` callback
        // (zero direct calls to `applyInteractiveDragSample` or `endInteractiveWindowDrag`!):
        d3.simulatedMouseLocation = NSPoint(x: 680, y: 650)
        guard let synthDrag = NSEvent.mouseEvent(
            with: .leftMouseDragged,
            location: NSPoint(x: 80, y: 28),
            modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: win.windowNumber,
            context: nil,
            eventNumber: 1,
            clickCount: 1,
            pressure: 1.0
        ), let synthUp = NSEvent.mouseEvent(
            with: .leftMouseUp,
            location: NSPoint(x: 80, y: 28),
            modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime + 0.01,
            windowNumber: win.windowNumber,
            context: nil,
            eventNumber: 2,
            clickCount: 1,
            pressure: 0.0
        ) else {
            fputs("selftest failed: unable to construct synthetic NSEvent drag/up events\n", stderr)
            return 1
        }
        NSApp.postEvent(synthDrag, atStart: false)
        NSApp.postEvent(synthUp, atStart: false)
        let evDeadline = Date().addingTimeInterval(1.0)
        while Date() < evDeadline && d3.activeDragSession != nil {
            if let ev = NSApp.nextEvent(
                matching: .any,
                until: Date().addingTimeInterval(0.02),
                inMode: .default,
                dequeue: true
            ) {
                NSApp.sendEvent(ev)
            }
        }
        guard d3.activeDragSession == nil && d3.localDragMonitor == nil && d3.globalDragMonitor == nil,
              win.frame.origin.x == 600 && win.frame.origin.y == 620,
              let bridgedSaved = d3.savedBarTopLeft,
              bridgedSaved.x == 600 && bridgedSaved.y == 676 else {
            fputs("selftest failed: NSEvent monitor drag produced wrong frame=\(win.frame) saved=\(String(describing: d3.savedBarTopLeft))\n", stderr)
            return 1
        }

        // 7c. Double-click on `#bar-drag-grip` MUST post `{ action: "resetPosition" }` -> WindowBridge -> reset to (420, 820):
        var resetDone = false
        wv.evaluateJavaScript(
            "document.getElementById('bar-drag-grip').dispatchEvent(new MouseEvent('dblclick', { bubbles: true, cancelable: true, button: 0 })); true;"
        ) { _, _ in resetDone = true }
        let resetDeadline = Date().addingTimeInterval(1.0)
        while Date() < resetDeadline && (!resetDone || d3.savedBarTopLeft != nil) {
            RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        guard d3.savedBarTopLeft == nil && win.frame.origin.x == 420 && win.frame.origin.y == 820 else {
            fputs("selftest failed: dblclick on #bar-drag-grip did not reset frame=\(win.frame) saved=\(String(describing: d3.savedBarTopLeft))\n", stderr)
            return 1
        }
    }

    print("MINI_BAR_SELFTEST_OK")
    return 0
}

if CommandLine.arguments.contains("--self-test-mini-bar") {
    exit(runMiniBarSelfTest())
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
