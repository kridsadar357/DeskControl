import UIKit
import AVFoundation
import CoreMedia

/// Hardware H.264 renderer: converts Annex-B access units to AVCC samples and feeds
/// an `AVSampleBufferDisplayLayer` (VideoToolbox decode under the hood).
final class H264DisplayLayerView: UIView {
    override class var layerClass: AnyClass { AVSampleBufferDisplayLayer.self }
    var displayLayer: AVSampleBufferDisplayLayer { layer as! AVSampleBufferDisplayLayer }

    /// Asked when the decoder needs a fresh IDR (no parameter sets yet, or the layer failed).
    var onNeedKeyframe: (() -> Void)?

    private let queue = DispatchQueue(label: "deskcontrol.h264")
    private var formatDesc: CMVideoFormatDescription?
    private var sps: Data?
    private var pps: Data?
    private var waitingForKeyframe = true
    private var lastKeyframeRequest = Date.distantPast

    override init(frame: CGRect) {
        super.init(frame: frame)
        displayLayer.videoGravity = .resize
        displayLayer.backgroundColor = UIColor.black.cgColor
        isUserInteractionEnabled = false
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    func reset() {
        queue.async {
            self.formatDesc = nil
            self.sps = nil
            self.pps = nil
            self.waitingForKeyframe = true
            DispatchQueue.main.async { self.displayLayer.flushAndRemoveImage() }
        }
    }

    func enqueueAnnexB(_ data: Data, timestampMs: UInt64) {
        queue.async { self.process(data, timestampMs: timestampMs) }
    }

    private func requestKeyframe() {
        if Date().timeIntervalSince(lastKeyframeRequest) > 1 {
            lastKeyframeRequest = Date()
            onNeedKeyframe?()
        }
    }

    private func process(_ data: Data, timestampMs: UInt64) {
        var newSps: Data?
        var newPps: Data?
        var hasIdr = false
        var avcc = Data()
        for nalu in Self.splitAnnexB(data) {
            guard let first = nalu.first else { continue }
            switch first & 0x1F {
            case 7: newSps = nalu
            case 8: newPps = nalu
            case 9: continue // access unit delimiter
            default:
                if first & 0x1F == 5 { hasIdr = true }
                var beLen = UInt32(nalu.count).bigEndian
                avcc.append(Data(bytes: &beLen, count: 4))
                avcc.append(nalu)
            }
        }

        // (Re)build the format description whenever the parameter sets change
        // (resolution change, monitor switch, encoder restart).
        if let s = newSps, let p = newPps, s != sps || p != pps || formatDesc == nil {
            sps = s
            pps = p
            var desc: CMVideoFormatDescription?
            let status = s.withUnsafeBytes { sBuf -> OSStatus in
                p.withUnsafeBytes { pBuf -> OSStatus in
                    let ptrs = [sBuf.bindMemory(to: UInt8.self).baseAddress!,
                                pBuf.bindMemory(to: UInt8.self).baseAddress!]
                    let sizes = [s.count, p.count]
                    return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        allocator: kCFAllocatorDefault, parameterSetCount: 2,
                        parameterSetPointers: ptrs, parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4, formatDescriptionOut: &desc)
                }
            }
            if status == noErr, let desc {
                formatDesc = desc
                DispatchQueue.main.async { self.displayLayer.flush() }
            }
        }

        if waitingForKeyframe {
            guard hasIdr, formatDesc != nil else { requestKeyframe(); return }
            waitingForKeyframe = false
        }
        guard let fmt = formatDesc, !avcc.isEmpty else { return }

        var blockBuf: CMBlockBuffer?
        let count = avcc.count
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: count,
            blockAllocator: kCFAllocatorDefault, customBlockSource: nil,
            offsetToData: 0, dataLength: count, flags: 0, blockBufferOut: &blockBuf) == noErr,
              let bb = blockBuf else { return }
        avcc.withUnsafeBytes { raw in
            _ = CMBlockBufferReplaceDataBytes(with: raw.baseAddress!, blockBuffer: bb,
                                              offsetIntoDestination: 0, dataLength: count)
        }

        var timing = CMSampleTimingInfo(duration: .invalid,
                                        presentationTimeStamp: CMTime(value: Int64(timestampMs), timescale: 1000),
                                        decodeTimeStamp: .invalid)
        var sizes = [count]
        var sampleBuf: CMSampleBuffer?
        guard CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault, dataBuffer: bb, formatDescription: fmt,
            sampleCount: 1, sampleTimingEntryCount: 1, sampleTimingArray: &timing,
            sampleSizeEntryCount: 1, sampleSizeArray: &sizes, sampleBufferOut: &sampleBuf) == noErr,
              let sb = sampleBuf else { return }

        // Low-latency: show as soon as decoded instead of waiting on a timebase.
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: true),
           CFArrayGetCount(attachments) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(dict,
                                 Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                                 Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
        }

        DispatchQueue.main.async {
            if self.displayLayer.status == .failed {
                self.displayLayer.flush()
                self.queue.async {
                    self.waitingForKeyframe = true
                    self.requestKeyframe()
                }
                return
            }
            self.displayLayer.enqueue(sb)
        }
    }

    static func splitAnnexB(_ data: Data) -> [Data] {
        let bytes = [UInt8](data)
        var starts: [(Int, Int)] = []
        var i = 0
        while i + 2 < bytes.count {
            if bytes[i] == 0 && bytes[i + 1] == 0 {
                if bytes[i + 2] == 1 { starts.append((i, i + 3)); i += 3; continue }
                if i + 3 < bytes.count && bytes[i + 2] == 0 && bytes[i + 3] == 1 {
                    starts.append((i, i + 4)); i += 4; continue
                }
            }
            i += 1
        }
        return starts.enumerated().map { idx, st in
            let end = idx + 1 < starts.count ? starts[idx + 1].0 : bytes.count
            return Data(bytes[st.1..<end])
        }
    }
}
