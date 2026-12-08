import SwiftUI
import UIKit
import AVFoundation

enum PointerMode: String, CaseIterable, Identifiable {
    case touchpad = "Touchpad"
    case direct = "Direct"
    var id: String { rawValue }
}

/// Full-screen remote desktop surface: renders H.264, maps touch gestures to remote mouse
/// input, and hosts a hidden text field that bridges the iOS keyboard (incl. Thai IME).
final class RemoteScreenUIView: UIView, UIGestureRecognizerDelegate {
    let video = H264DisplayLayerView(frame: .zero)
    private let canvas = UIView()
    private let cursor = UIImageView()
    let keyboardField = KeyboardProxyField()

    weak var bridge: DeskControlBridge?
    var mode: PointerMode = .touchpad { didSet { updateCursorVisibility() } }
    var frameSize: CGSize = .zero { didSet { if oldValue != frameSize { setNeedsLayout() } } }

    private var zoom: CGFloat = 1
    private var offset: CGPoint = .zero          // top-left of the zoomed canvas, in view coords
    private var cursorNorm = CGPoint(x: 0.5, y: 0.5)
    private var scrollAccum = CGPoint.zero
    private var pinchStartZoom: CGFloat = 1
    private var dragging = false

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .black
        clipsToBounds = true
        canvas.backgroundColor = .black
        addSubview(canvas)
        canvas.addSubview(video)

        let cfg = UIImage.SymbolConfiguration(pointSize: 22, weight: .regular)
        cursor.image = UIImage(systemName: "cursorarrow", withConfiguration: cfg)?
            .withTintColor(.white, renderingMode: .alwaysOriginal)
        cursor.layer.shadowColor = UIColor.black.cgColor
        cursor.layer.shadowOpacity = 0.9
        cursor.layer.shadowRadius = 1.5
        cursor.layer.shadowOffset = .zero
        cursor.sizeToFit()
        canvas.addSubview(cursor)

        keyboardField.frame = CGRect(x: -100, y: -100, width: 10, height: 10)
        addSubview(keyboardField)

        installGestures()
        updateCursorVisibility()
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    // MARK: Layout & viewport

    private var fittedRect: CGRect {
        let size = frameSize == .zero ? CGSize(width: 16, height: 9) : frameSize
        return AVMakeRect(aspectRatio: size, insideRect: bounds)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        applyViewport()
    }

    private func applyViewport() {
        let base = fittedRect
        let size = CGSize(width: base.width * zoom, height: base.height * zoom)
        if zoom <= 1.001 {
            offset = base.origin
        } else {
            // Clamp so the zoomed canvas always covers the screen where it can.
            func clamp(_ v: CGFloat, content: CGFloat, viewport: CGFloat) -> CGFloat {
                content <= viewport ? (viewport - content) / 2 : min(0, max(viewport - content, v))
            }
            offset = CGPoint(x: clamp(offset.x, content: size.width, viewport: bounds.width),
                             y: clamp(offset.y, content: size.height, viewport: bounds.height))
        }
        canvas.frame = CGRect(origin: offset, size: size)
        video.frame = canvas.bounds
        positionCursor()
    }

    private func positionCursor() {
        let p = CGPoint(x: cursorNorm.x * canvas.bounds.width, y: cursorNorm.y * canvas.bounds.height)
        // SF "cursorarrow" tip sits near the top-left of its bounds.
        cursor.frame.origin = CGPoint(x: p.x - 5, y: p.y - 3)
    }

    /// Keeps the remote cursor inside the visible area when zoomed in.
    private func followCursor() {
        guard zoom > 1.001 else { return }
        let p = CGPoint(x: offset.x + cursorNorm.x * canvas.bounds.width,
                        y: offset.y + cursorNorm.y * canvas.bounds.height)
        let margin: CGFloat = 60
        if p.x < margin { offset.x += margin - p.x }
        if p.x > bounds.width - margin { offset.x -= p.x - (bounds.width - margin) }
        if p.y < margin { offset.y += margin - p.y }
        if p.y > bounds.height - margin { offset.y -= p.y - (bounds.height - margin) }
        applyViewport()
    }

    private func updateCursorVisibility() {
        cursor.isHidden = mode != .touchpad
    }

    func resetView() {
        zoom = 1
        cursorNorm = CGPoint(x: 0.5, y: 0.5)
        setNeedsLayout()
    }

    /// Normalized (0…1) remote coordinate for a point in this view.
    private func norm(_ p: CGPoint) -> CGPoint {
        let c = convert(p, to: canvas)
        return CGPoint(x: min(max(c.x / max(canvas.bounds.width, 1), 0), 1),
                       y: min(max(c.y / max(canvas.bounds.height, 1), 0), 1))
    }

    /// The point that clicks act on: the virtual cursor (touchpad) or the finger (direct).
    private func target(for g: UIGestureRecognizer) -> CGPoint {
        mode == .touchpad ? cursorNorm : norm(g.location(in: self))
    }

    private func moveRemote(to n: CGPoint) {
        cursorNorm = n
        positionCursor()
        bridge?.sendMouseMove(x: Float(n.x), y: Float(n.y))
    }

    // MARK: Gestures

    private func installGestures() {
        let tap = UITapGestureRecognizer(target: self, action: #selector(onTap(_:)))
        let twoTap = UITapGestureRecognizer(target: self, action: #selector(onTwoFingerTap(_:)))
        twoTap.numberOfTouchesRequired = 2
        let long = UILongPressGestureRecognizer(target: self, action: #selector(onLongPress(_:)))
        long.minimumPressDuration = 0.5
        // Tap, then touch-and-hold-and-move = drag with the left button held.
        let dragPress = UILongPressGestureRecognizer(target: self, action: #selector(onDragPress(_:)))
        dragPress.numberOfTapsRequired = 1
        dragPress.minimumPressDuration = 0.12
        dragPress.allowableMovement = .greatestFiniteMagnitude
        let pan = UIPanGestureRecognizer(target: self, action: #selector(onPan(_:)))
        pan.maximumNumberOfTouches = 1
        pan.require(toFail: dragPress)
        let scroll = UIPanGestureRecognizer(target: self, action: #selector(onScroll(_:)))
        scroll.minimumNumberOfTouches = 2
        scroll.maximumNumberOfTouches = 2
        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(onPinch(_:)))

        for g in [tap, twoTap, long, dragPress, pan, scroll, pinch] as [UIGestureRecognizer] {
            g.delegate = self
            addGestureRecognizer(g)
        }
    }

    func gestureRecognizer(_ g: UIGestureRecognizer,
                           shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
        // Pinch-zoom and two-finger scroll may run together.
        (g is UIPinchGestureRecognizer && other is UIPanGestureRecognizer)
            || (g is UIPanGestureRecognizer && other is UIPinchGestureRecognizer)
    }

    @objc private func onTap(_ g: UITapGestureRecognizer) {
        let t = target(for: g)
        if mode == .direct { moveRemote(to: t) }
        bridge?.click(0, x: Float(t.x), y: Float(t.y))
    }

    @objc private func onTwoFingerTap(_ g: UITapGestureRecognizer) {
        let t = mode == .touchpad ? cursorNorm : norm(g.location(in: self))
        bridge?.click(1, x: Float(t.x), y: Float(t.y))
    }

    @objc private func onLongPress(_ g: UILongPressGestureRecognizer) {
        guard g.state == .began else { return }
        let t = target(for: g)
        if mode == .direct { moveRemote(to: t) }
        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        bridge?.click(1, x: Float(t.x), y: Float(t.y))
    }

    private var dragLast: CGPoint = .zero
    @objc private func onDragPress(_ g: UILongPressGestureRecognizer) {
        let loc = g.location(in: self)
        switch g.state {
        case .began:
            dragging = true
            dragLast = loc
            let t = target(for: g)
            if mode == .direct { moveRemote(to: t) }
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            bridge?.sendMouseButton(0, pressed: true, x: Float(t.x), y: Float(t.y))
        case .changed:
            if mode == .direct {
                moveRemote(to: norm(loc))
            } else {
                moveRelative(dx: loc.x - dragLast.x, dy: loc.y - dragLast.y, velocity: .zero)
            }
            dragLast = loc
        default:
            guard dragging else { return }
            dragging = false
            bridge?.sendMouseButton(0, pressed: false, x: Float(cursorNorm.x), y: Float(cursorNorm.y))
        }
    }

    @objc private func onPan(_ g: UIPanGestureRecognizer) {
        if mode == .direct {
            moveRemote(to: norm(g.location(in: self)))
            return
        }
        let d = g.translation(in: self)
        g.setTranslation(.zero, in: self)
        moveRelative(dx: d.x, dy: d.y, velocity: g.velocity(in: self))
    }

    private func moveRelative(dx: CGFloat, dy: CGFloat, velocity: CGPoint) {
        let speed = hypot(velocity.x, velocity.y)
        let accel = 1 + min(speed / 1200, 1.5)
        let w = max(canvas.bounds.width, 1), h = max(canvas.bounds.height, 1)
        let n = CGPoint(x: min(max(cursorNorm.x + dx * accel / w, 0), 1),
                        y: min(max(cursorNorm.y + dy * accel / h, 0), 1))
        moveRemote(to: n)
        followCursor()
    }

    @objc private func onScroll(_ g: UIPanGestureRecognizer) {
        let d = g.translation(in: self)
        g.setTranslation(.zero, in: self)
        // Natural scrolling: fingers down → content down → wheel up (positive).
        scrollAccum.x += -d.x * 4
        scrollAccum.y += d.y * 4
        let sx = Int32(scrollAccum.x), sy = Int32(scrollAccum.y)
        if abs(sy) >= 30 || abs(sx) >= 30 {
            bridge?.sendWheel(dx: abs(sx) >= 30 ? sx : 0, dy: abs(sy) >= 30 ? sy : 0)
            if abs(sx) >= 30 { scrollAccum.x -= CGFloat(sx) }
            if abs(sy) >= 30 { scrollAccum.y -= CGFloat(sy) }
        }
        if g.state == .ended || g.state == .cancelled { scrollAccum = .zero }
    }

    @objc private func onPinch(_ g: UIPinchGestureRecognizer) {
        switch g.state {
        case .began:
            pinchStartZoom = zoom
        case .changed:
            let focal = g.location(in: self)
            let before = CGPoint(x: (focal.x - offset.x) / canvas.bounds.width,
                                 y: (focal.y - offset.y) / canvas.bounds.height)
            zoom = min(max(pinchStartZoom * g.scale, 1), 5)
            let base = fittedRect
            let size = CGSize(width: base.width * zoom, height: base.height * zoom)
            // Keep the content under the fingers anchored while zooming.
            offset = CGPoint(x: focal.x - before.x * size.width, y: focal.y - before.y * size.height)
            applyViewport()
        default:
            break
        }
    }
}

/// Hidden text field that turns iOS keyboard input (English, Thai, emoji, dictation) into
/// remote Unicode text, and Backspace/Return into virtual keys.
final class KeyboardProxyField: UITextField, UITextFieldDelegate {
    private static let sentinel = "\u{200B}"
    var onText: ((String) -> Void)?
    var onKey: ((UInt16) -> Void)?

    override init(frame: CGRect) {
        super.init(frame: frame)
        delegate = self
        autocorrectionType = .no
        autocapitalizationType = .none
        spellCheckingType = .no
        smartQuotesType = .no
        smartDashesType = .no
        smartInsertDeleteType = .no
        returnKeyType = .default
        keyboardAppearance = .dark
        text = Self.sentinel
        addTarget(self, action: #selector(changed), for: .editingChanged)
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    override func deleteBackward() {
        if (text ?? "").isEmpty || text == Self.sentinel {
            onKey?(VK.back)
            text = Self.sentinel
        } else {
            super.deleteBackward()
        }
    }

    @objc private func changed() {
        // Wait while an IME is composing (marked text), then send the committed text.
        guard markedTextRange == nil else { return }
        let current = text ?? ""
        if current.isEmpty {
            onKey?(VK.back)
        } else {
            let committed = current.replacingOccurrences(of: Self.sentinel, with: "")
            if !committed.isEmpty { onText?(committed) }
        }
        text = Self.sentinel
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        onKey?(VK.enter)
        return false
    }
}

struct RemoteScreen: UIViewRepresentable {
    @ObservedObject var bridge: DeskControlBridge
    var mode: PointerMode
    @Binding var keyboardVisible: Bool
    var resetToken: Int

    final class Coordinator {
        var resetToken = 0
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> RemoteScreenUIView {
        let v = RemoteScreenUIView(frame: .zero)
        v.bridge = bridge
        v.video.onNeedKeyframe = { [weak bridge] in bridge?.requestKeyframe() }
        bridge.onH264Frame = { [weak v] _, _, _, _, ts, data in
            v?.video.enqueueAnnexB(data, timestampMs: ts)
        }
        v.keyboardField.onText = { [weak bridge] t in bridge?.sendText(t) }
        v.keyboardField.onKey = { [weak bridge] vk in bridge?.sendCombo([vk]) }
        return v
    }

    func updateUIView(_ v: RemoteScreenUIView, context: Context) {
        v.mode = mode
        v.frameSize = bridge.frameSize
        if context.coordinator.resetToken != resetToken {
            context.coordinator.resetToken = resetToken
            v.resetView()
        }
        DispatchQueue.main.async {
            if keyboardVisible, !v.keyboardField.isFirstResponder {
                v.keyboardField.becomeFirstResponder()
            } else if !keyboardVisible, v.keyboardField.isFirstResponder {
                v.keyboardField.resignFirstResponder()
            }
        }
    }

    static func dismantleUIView(_ v: RemoteScreenUIView, coordinator: Coordinator) {
        v.bridge?.onH264Frame = nil
        v.video.reset()
    }
}
