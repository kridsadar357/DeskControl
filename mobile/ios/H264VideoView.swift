import SwiftUI
import AVFoundation
import CoreMedia

final class H264DisplayLayerView: UIView {
    override class var layerClass: AnyClass { AVSampleBufferDisplayLayer.self }
    var displayLayer: AVSampleBufferDisplayLayer { layer as! AVSampleBufferDisplayLayer }

    private var formatDesc: CMVideoFormatDescription?
    private var sps: Data?
    private var pps: Data?

    override init(frame: CGRect) {
        super.init(frame: frame)
        displayLayer.videoGravity = .resizeAspect
        displayLayer.backgroundColor = UIColor.black.cgColor
    }
    required init?(coder: NSCoder) { fatalError() }

    func enqueueAnnexB(_ data: Data, timestampMs: UInt64) {
        let nalus = splitAnnexB(data)
        var avccPayload = Data()
        for nalu in nalus {
            guard let first = nalu.first else { continue }
            let ntype = first & 0x1F
            if ntype == 7 { sps = nalu; continue }
            if ntype == 8 { pps = nalu; continue }
            var beLen = UInt32(nalu.count).bigEndian
            avccPayload.append(Data(bytes: &beLen, count: 4))
            avccPayload.append(nalu)
        }
        if formatDesc == nil, let sps, let pps {
            sps.withUnsafeBytes { sBuf in
                pps.withUnsafeBytes { pBuf in
                    let ptrs = [sBuf.bindMemory(to: UInt8.self).baseAddress!, pBuf.bindMemory(to: UInt8.self).baseAddress!]
                    let sizes = [sps.count, pps.count]
                    CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        allocator: kCFAllocatorDefault, parameterSetCount: 2,
                        parameterSetPointers: ptrs, parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4, formatDescriptionOut: &formatDesc
                    )
                }
            }
        }
        guard let fmt = formatDesc, !avccPayload.isEmpty else { return }

        var blockBuf: CMBlockBuffer?
        let count = avccPayload.count
        avccPayload.withUnsafeBytes { raw in
            CMBlockBufferCreateWithMemoryBlock(
                allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: count,
                blockAllocator: kCFAllocatorDefault, customBlockSource: nil,
                offsetToData: 0, dataLength: count, flags: 0, blockBufferOut: &blockBuf
            )
            if let bb = blockBuf, let base = raw.baseAddress {
                CMBlockBufferReplaceDataBytes(with: base, blockBuffer: bb, offsetIntoDestination: 0, dataLength: count)
            }
        }
        guard let bb = blockBuf else { return }
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: Int64(timestampMs), timescale: 1000),
            decodeTimeStamp: .invalid
        )
        var sampleBuf: CMSampleBuffer?
        CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault, dataBuffer: bb, formatDescription: fmt,
            sampleCount: 1, sampleTimingEntryCount: 1, sampleTimingArray: &timing,
            sampleSizeEntryCount: 0, sampleSizeArray: nil, sampleBufferOut: &sampleBuf
        )
        if let sb = sampleBuf {
            DispatchQueue.main.async {
                if self.displayLayer.status == .failed { self.displayLayer.flush() }
                self.displayLayer.enqueue(sb)
            }
        }
    }

    private func splitAnnexB(_ data: Data) -> [Data] {
        var starts: [(Int, Int)] = []
        let bytes = [UInt8](data)
        var i = 0
        while i + 3 < bytes.count {
            if bytes[i] == 0 && bytes[i+1] == 0 {
                if bytes[i+2] == 1 { starts.append((i, i+3)); i += 3; continue }
                if i + 3 < bytes.count && bytes[i+2] == 0 && bytes[i+3] == 1 { starts.append((i, i+4)); i += 4; continue }
            }
            i += 1
        }
        return starts.enumerated().map { idx, st in
            let end = idx + 1 < starts.count ? starts[idx + 1].0 : bytes.count
            return data.subdata(in: st.1..<end)
        }
    }
}
