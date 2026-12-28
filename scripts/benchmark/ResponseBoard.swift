// Standalone diagnostic. No IPC with the agent and no list of target positions.
import AppKit
import QuartzCore

private func record(_ line: String) {
    print(line)
    fflush(stdout)
}

private let blue = NSColor(srgbRed: 0.24, green: 0.60, blue: 0.98, alpha: 1)
private let slate = NSColor(srgbRed: 0.09, green: 0.11, blue: 0.15, alpha: 1)

private func tile(_ i: Int) -> NSRect {
    NSRect(x: (i % 16) * 34 + 1, y: (i / 16) * 34 + 1, width: 32, height: 32)
}

// A single custom-drawn control. No accessible child, value, name or
// position identifies the selected cell. A press on the control's center,
// a gap or a different tile counts as a miss.
final class ColourPad: NSButton {
    var patch = NSRect.zero
    var duplicate = NSRect.zero
    var freePlacement = false
    private(set) var down: NSPoint?

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func mouseDown(with event: NSEvent) {
        down = convert(event.locationInWindow, from: nil)
        defer { down = nil }
        super.mouseDown(with: event)
    }

    override func draw(_ dirtyRect: NSRect) {
        slate.setFill()
        if freePlacement {
            bounds.fill()
        } else {
            for i in 0..<256 { tile(i).fill() }
        }
        blue.setFill()
        patch.fill()
        duplicate.fill()
    }
}

final class CueButton: NSButton {
    var isTile = false
    var paint: NSColor?
    var selectedCue = false {
        didSet { needsDisplay = true }
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    // The standard visual board changes only the paint. The moving board
    // also shuffles every button's position before choosing the next cue.
    override func draw(_ dirtyRect: NSRect) {
        if isTile {
            // All cells have the same stable, accessible name and bounds for
            // their lifetime. The selected cell changes only its fill.
            (selectedCue ? blue : slate).setFill()
            bounds.fill()
            return
        }
        let fill = selectedCue ? NSColor(srgbRed: 0.03, green: 0.53, blue: 0.23, alpha: 1)
                               : NSColor(white: 0.26, alpha: 1)
        (paint ?? fill).setFill()
        if bounds.width == bounds.height {
            NSBezierPath(ovalIn: bounds).fill()
        } else {
            NSBezierPath(roundedRect: bounds, xRadius: 8, yRadius: 8).fill()
        }
        let attrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: bounds.width < 60 ? 10 : 14, weight: .medium), .foregroundColor: NSColor.white
        ]
        let text = NSAttributedString(string: title, attributes: attrs)
        text.draw(at: NSPoint(x: (bounds.width - text.size().width) / 2,
                              y: (bounds.height - text.size().height) / 2))
    }
}

final class BoardPanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
    override func sendEvent(_ event: NSEvent) {
        if event.type == .leftMouseDown { record("down") }
        super.sendEvent(event)
    }
}

final class ResponseBoard: NSObject {
    let panel = BoardPanel(contentRect: NSRect(x: 0, y: 0, width: 576, height: 268),
                           styleMask: [.borderless, .nonactivatingPanel],
                           backing: .buffered, defer: false)
    private var buttons: [CueButton] = []
    private var pad: ColourPad?
    private var icon: CueButton?
    private var selected = -1
    private var random = UInt64(CommandLine.arguments[2])!
    private let mode = CommandLine.arguments[1]
    private let scenario = CommandLine.arguments.count > 4 ? CommandLine.arguments[4] : "standard"
    private var onset = 0.0
    private var first = 0.0
    private var total = 0
    private var cursor = NSEvent.mouseLocation
    // In the palette case every control is saturated. Exactly one has the
    // requested hue. The title and accessibility value stay unchanged.
    private let palette = [
        NSColor(srgbRed: 0.76, green: 0.11, blue: 0.13, alpha: 1),
        NSColor(srgbRed: 0.87, green: 0.46, blue: 0.04, alpha: 1),
        NSColor(srgbRed: 0.84, green: 0.81, blue: 0.08, alpha: 1),
        NSColor(srgbRed: 0.03, green: 0.53, blue: 0.23, alpha: 1),
        NSColor(srgbRed: 0.10, green: 0.34, blue: 0.82, alpha: 1),
        NSColor(srgbRed: 0.54, green: 0.16, blue: 0.73, alpha: 1)
    ]

    func start() {
        let screen = NSScreen.screens[0].visibleFrame
        let dense = scenario == "dense"
        let surface = scenario == "surface" || scenario == "free" || scenario.hasPrefix("square-")
        let grid = scenario == "grid" || surface
        let titledPad = scenario == "square-window"
        if scenario == "window" || titledPad {
            panel.styleMask = [.titled, .closable, .miniaturizable, .resizable, .nonactivatingPanel]
            panel.setContentSize(NSSize(width: 576, height: 268))
        }
        if dense { panel.setContentSize(NSSize(width: 800, height: 400)) }
        // AppKit can extend the accessibility frame one point beyond a
        // borderless control. Keep all edges inside the window on both boards.
        // A titled window has transparent rounded corners. Keep a solid
        // border around the same pad and retain the normal window controls.
        let padInset: CGFloat = titledPad ? 24 : 2
        if grid {
            let size = 544 + 2 * padInset
            panel.setContentSize(NSSize(width: size, height: size))
        }
        panel.setFrameOrigin(NSPoint(x: screen.maxX - panel.frame.width - 18, y: screen.minY + 24))
        if grid {
            panel.animationBehavior = .none
            panel.hasShadow = false
        }
        panel.isFloatingPanel = false
        panel.hidesOnDeactivate = false
        panel.level = .normal
        panel.backgroundColor = NSColor(white: grid ? 0.48 : 0.12, alpha: 1)
        panel.title = "Response test"
        if surface {
            let pad = ColourPad(title: scenario == "square-unsafe" ? "Delete" : "Colour pad",
                                target: self, action: #selector(pressed(_:)))
            pad.frame = panel.contentView!.bounds.insetBy(dx: padInset, dy: padInset)
            pad.freePlacement = scenario == "free"
            pad.isBordered = false
            pad.isEnabled = scenario != "square-disabled"
            panel.contentView!.addSubview(pad)
            self.pad = pad
        }
        let count = surface ? 0 : (grid ? 256 : (dense ? 192 : 24))
        for i in 0..<count {
            let label = dense || scenario == "moving" ? "B\(i + 1)" : "Item \(i + 1)"
            let button = CueButton(title: label, target: self, action: #selector(pressed(_:)))
            button.tag = i
            if grid {
                button.isTile = true
                button.frame = tile(i).offsetBy(dx: 2, dy: 2)
            } else if dense {
                button.frame = NSRect(x: (i % 16) * 49 + 10, y: (i / 16) * 32 + 10,
                                      width: 45, height: 28)
            } else {
                button.frame = NSRect(x: (i % 6) * 92 + 16, y: (i / 6) * 60 + 20,
                                      width: 84, height: 46)
            }
            button.isBordered = false
            panel.contentView!.addSubview(button)
            buttons.append(button)
        }
        if scenario == "icon" || scenario == "overlap" {
            let icon = CueButton(title: "", target: self, action: #selector(pressed(_:)))
            icon.tag = -1
            icon.frame = NSRect(x: 15, y: 1, width: 24, height: 14)
            icon.isBordered = false
            panel.contentView!.addSubview(icon)
            self.icon = icon
        }
        if scenario == "secure" || scenario == "square-secure" {
            // Empty field. No password or other user input is ever supplied.
            panel.contentView!.addSubview(NSSecureTextField(frame: NSRect(x: 12, y: 1, width: 80, height: 16)))
        }
        if scenario == "over-budget" {
            for i in 0..<520 {
                let item = NSTextField(labelWithString: "Note")
                item.frame = NSRect(x: i, y: 2, width: 1, height: 12)
                panel.contentView!.addSubview(item)
            }
        }
        panel.orderFrontRegardless()
        DispatchQueue.main.asyncAfter(deadline: .now() + (grid ? 1.1 : 0.45)) { self.move() }
    }

    private func drawIndex(_ count: Int) -> Int {
        random = random &* 6364136223846793005 &+ 1
        return Int((random >> 32) % UInt64(count))
    }

    private func move() {
        let last = selected
        if let pad {
            if pad.freePlacement {
                let lastPatch = pad.patch
                repeat {
                    let side = 18 + drawIndex(41)
                    pad.patch = NSRect(x: 6 + drawIndex(532 - side), y: 6 + drawIndex(532 - side),
                                       width: side, height: side)
                } while pad.patch.intersects(lastPatch)
            } else if total > 0 && (scenario == "square-still" || scenario == "square-jitter") {
                if scenario == "square-jitter" { pad.patch.origin.x += 1 }
            } else {
                repeat { selected = drawIndex(256) } while selected == last
                pad.patch = scenario == "square-empty" ? .zero : tile(selected)
                if scenario == "square-duplicate" { pad.duplicate = tile((selected + 1) % 256) }
            }
            pad.needsDisplay = true
            present()
            return
        }
        let moving = scenario == "moving"
        let previous = last >= 0 ? buttons[last].frame : .zero
        if moving {
            // Nonoverlapping cells, with a new permutation and random offsets
            // on every presentation. No positions leave the board process.
            var cells = Array(buttons.indices)
            for i in cells.indices.reversed() where i > 0 {
                cells.swapAt(i, drawIndex(i + 1))
            }
            for (button, cell) in zip(buttons, cells) {
                let x = cell % 6 * 96 + 6 + drawIndex(43)
                let y = cell / 6 * 64 + 8 + drawIndex(19)
                var frame = NSRect(x: x, y: y, width: 40, height: 40)
                if button.frame == frame { frame.origin.x += 1 }
                button.frame = frame
            }
        }
        repeat {
            selected = drawIndex(buttons.count)
        } while selected == last || (moving && previous.intersects(buttons[selected].frame))
        if scenario == "overlap" {
            // Cover the intended point while leaving most of the colour visible.
            let target = buttons[selected].frame
            icon?.setFrameOrigin(NSPoint(x: target.midX - 12, y: target.midY - 7))
        }
        for button in buttons {
            let duplicate = scenario == "duplicate" && button.tag == (selected + 1) % buttons.count
            if scenario == "grid" && button.tag != last && button.tag != selected { continue }
            button.selectedCue = button.tag == selected || duplicate
            if scenario == "palette" {
                let offset = button.selectedCue ? 0 : 1 + drawIndex(palette.count - 1)
                button.paint = palette[(total + offset) % palette.count]
            }
            if mode == "label" { button.title = button.selectedCue ? "Target" : "Other" }
            if scenario == "disabled" { button.isEnabled = !button.selectedCue }
            if scenario == "unsafe" && button.selectedCue { button.title = "Delete" }
        }
        present()
    }

    private func present() {
        // Start at application presentation, before committing the draw. This
        // clock includes rendering and the time to obtain the next instruction.
        onset = CACurrentMediaTime()
        if total == 0 {
            first = onset
            cursor = NSEvent.mouseLocation
        }
        panel.displayIfNeeded()
        CATransaction.flush()
        record("ready \(total)")
    }

    @objc private func pressed(_ button: NSButton) {
        let now = CACurrentMediaTime()
        if let pad {
            guard button === pad, let point = pad.down, pad.patch.contains(point),
                  let up = NSApp.currentEvent, up.type == .leftMouseUp, up.window === panel,
                  pad.patch.contains(pad.convert(up.locationInWindow, from: nil))
            else { record("miss"); return }
        } else if selected < 0 || button.tag != selected {
            record("miss")
            return
        }
        let drift = NSEvent.mouseLocation != cursor ? 1 : 0
        record("hit \((now - onset) * 1000) \((now - first) * 1000) \(drift)")
        total += 1
        move()
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let board = ResponseBoard()
board.start()
Timer.scheduledTimer(withTimeInterval: Double(CommandLine.arguments[3])!, repeats: false) { _ in
    app.terminate(nil)
}
app.run()
