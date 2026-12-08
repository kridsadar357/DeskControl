import AVFoundation

/// Plays the host's PCM stream (interleaved Int16, typically 48 kHz stereo) through AVAudioEngine.
final class RemoteAudioPlayer {
    private let engine = AVAudioEngine()
    private let node = AVAudioPlayerNode()
    private let queue = DispatchQueue(label: "deskcontrol.audio")
    private var format: AVAudioFormat?
    private var pendingBuffers = 0
    private var started = false

    func start() {
        queue.async {
            guard !self.started else { return }
            let session = AVAudioSession.sharedInstance()
            try? session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
            try? session.setActive(true)
            self.engine.attach(self.node)
            self.started = true
        }
    }

    func stop() {
        queue.async {
            guard self.started else { return }
            self.node.stop()
            self.engine.stop()
            if self.format != nil { self.engine.disconnectNodeOutput(self.node) }
            self.engine.detach(self.node)
            self.format = nil
            self.pendingBuffers = 0
            self.started = false
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
        }
    }

    func enqueue(sampleRate: UInt32, channels: UInt16, pcm: Data) {
        queue.async { self.play(sampleRate: sampleRate, channels: channels, pcm: pcm) }
    }

    private func play(sampleRate: UInt32, channels: UInt16, pcm: Data) {
        guard started, channels > 0, sampleRate > 0 else { return }
        let ch = Int(channels)
        if format == nil || format!.sampleRate != Double(sampleRate) || Int(format!.channelCount) != ch {
            guard let f = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: Double(sampleRate),
                                        channels: AVAudioChannelCount(ch), interleaved: false) else { return }
            node.stop()
            engine.stop()
            if format != nil { engine.disconnectNodeOutput(node) }
            engine.connect(node, to: engine.mainMixerNode, format: f)
            format = f
            do { try engine.start() } catch { return }
            node.play()
        }
        // Drop audio rather than build latency if the network delivered a burst.
        guard pendingBuffers < 12, let fmt = format else { return }

        let frames = pcm.count / (2 * ch)
        guard frames > 0, let buf = AVAudioPCMBuffer(pcmFormat: fmt, frameCapacity: AVAudioFrameCount(frames)) else { return }
        buf.frameLength = AVAudioFrameCount(frames)
        pcm.withUnsafeBytes { raw in
            let src = raw.bindMemory(to: Int16.self)
            for c in 0..<ch {
                let dst = buf.floatChannelData![c]
                for i in 0..<frames {
                    dst[i] = Float(Int16(littleEndian: src[i * ch + c])) / 32768.0
                }
            }
        }
        pendingBuffers += 1
        node.scheduleBuffer(buf) { [weak self] in
            self?.queue.async { self?.pendingBuffers -= 1 }
        }
    }
}
