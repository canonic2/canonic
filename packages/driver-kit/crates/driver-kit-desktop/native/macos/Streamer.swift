// Live H.264 video and PCM sound for the controller helper. `Controller.swift`
// follows in the same file when a host builds it.
import AVFoundation
import ScreenCaptureKit
import VideoToolbox

// MARK: Live media

/// The manager's private media channel. `feed.rs` describes the packet.
enum Media {
    enum Kind: UInt8 { case ended, video, system, microphone }

    private static let lock = NSLock()
    /// The manager reads standard error. Frameworks also log there, so keep the
    /// channel and send their text nowhere.
    private static let output: Int32 = {
        // A program started from here must not hold the channel open.
        let channel = fcntl(STDERR_FILENO, F_DUPFD_CLOEXEC, 3)
        let nowhere = open("/dev/null", O_WRONLY)
        dup2(nowhere, STDERR_FILENO)
        close(nowhere)
        return channel
    }()

    static func prepare() { _ = output }

    /// Write one whole packet. A slow manager blocks here, and capture then skips
    /// frames instead of queueing them. Returns false once the manager stopped reading.
    @discardableResult
    static func send(_ kind: Kind, stream: UInt32, width: Int32 = 0, height: Int32 = 0,
                     keyframe: Bool = false, time: Double = 0, _ payload: Data = Data()) -> Bool {
        var packet = Data("DKLM".utf8)
        packet.append(contentsOf: [kind.rawValue, keyframe ? 1 : 0, 0, 0])
        func append<T: FixedWidthInteger>(_ value: T) {
            withUnsafeBytes(of: value.bigEndian) { packet.append(contentsOf: $0) }
        }
        append(stream)
        append(width)
        append(height)
        append(UInt64(max(0, time) * 1_000_000))
        append(UInt32(payload.count))
        packet.append(payload)
        lock.lock()
        defer { lock.unlock() }
        return packet.withUnsafeBytes { bytes in
            var sent = 0
            while sent < bytes.count {
                let count = write(output, bytes.baseAddress! + sent, bytes.count - sent)
                if count < 0 && errno == EINTR { continue }
                guard count > 0 else { return false }
                sent += count
            }
            return true
        }
    }
}

/// One live stream. Callbacks set the flags on the main run loop.
final class Streamer: NSObject, SCStreamDelegate, SCStreamOutput {
    static let format = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 48000, channels: 2,
                                      interleaved: true)!
    let id: UInt32
    let base = CMClockGetTime(CMClockGetHostTimeClock())
    let pictures = DispatchQueue(label: "pictures")
    let sounds = DispatchQueue(label: "sounds")
    let timer: DispatchSourceTimer
    /// The opening keyframe was sent.
    var began = false
    /// Nothing is capturing: before a start, or once the system confirmed the end.
    var stopped = true
    // Only used on `pictures`, which runs while the main thread waits for a request.
    var stream: SCStream?
    /// The system answered the request to start.
    var launched = false
    var cancelled = false
    var asking = false
    var encoder: VTCompressionSession?
    var last: CVPixelBuffer?
    var encoded = CMTime.zero
    var keyed = CMTime.zero
    var announced = false
    // Only used on `sounds`.
    var converters: [Media.Kind: AVAudioConverter] = [:]

    init(id: UInt32) {
        self.id = id
        timer = DispatchSource.makeTimerSource(queue: pictures)
        super.init()
        timer.setEventHandler { [weak self] in self?.idle() }
        timer.schedule(deadline: .now() + 1, repeating: 0.2)
        timer.resume()
    }

    func start(_ filter: SCContentFilter, _ config: SCStreamConfiguration) throws {
        config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        // One buffer stays here for idle frames.
        config.queueDepth = 5
        let encoder = try Self.encoder(config.width, config.height)
        let stream = SCStream(filter: filter, configuration: config, delegate: self)
        try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: pictures)
        if config.capturesAudio { try stream.addStreamOutput(self, type: .audio, sampleHandlerQueue: sounds) }
        if config.captureMicrophone {
            try stream.addStreamOutput(self, type: .microphone, sampleHandlerQueue: sounds)
        }
        pictures.sync {
            self.encoder = encoder
            self.stream = stream
        }
        stopped = false
        stream.startCapture { error in
            self.pictures.async {
                self.launched = true
                if error == nil { self.conclude() } else { self.finish() }
            }
        }
        guard wait(5, { self.began || self.stopped }), !stopped else {
            _ = stop()
            throw Refusal("STREAM_FAILED")
        }
    }

    func stop() -> Bool {
        halt()
        return wait(8) { self.stopped }
    }

    /// End capture, however late the system answers and whether or not anyone waits.
    func halt() {
        pictures.async {
            self.cancelled = true
            self.conclude()
        }
    }

    /// Ask until the system confirms. A stop that overtakes a slow start would
    /// leave it running, so wait for that answer first.
    func conclude() {
        guard cancelled, launched, !asking, let stream else { return }
        asking = true
        stream.stopCapture { error in
            self.pictures.async {
                if error == nil || (error as? SCStreamError)?.code == .attemptToStopStreamState {
                    return self.finish()
                }
                self.pictures.asyncAfter(deadline: .now() + 1) {
                    self.asking = false
                    self.conclude()
                }
            }
        }
    }

    /// The system confirmed the end.
    func finish() {
        guard stream != nil else { return }
        timer.cancel()
        if let encoder { VTCompressionSessionInvalidate(encoder) }
        encoder = nil
        last = nil
        stream = nil
        // Settle first. The manager can ask for another stream as soon as it hears.
        DispatchQueue.main.async { self.stopped = true }
        Media.send(.ended, stream: id)
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        pictures.async { self.finish() }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard sample.isValid else { return }
        switch type {
        case .screen:
            let info = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false)
                as? [[SCStreamFrameInfo: Any]]
            switch (info?.first?[.status] as? Int).flatMap(SCFrameStatus.init(rawValue:)) {
            case .complete:
                if let image = sample.imageBuffer { encode(image, at: sample.presentationTimeStamp) }
            case .blank, .suspended:
                // The picture is gone, not still, so stop repeating it.
                last = nil
            default: return
            }
        case .audio: sound(sample, .system)
        case .microphone: sound(sample, .microphone)
        @unknown default: return
        }
    }

    // MARK: Pictures

    static func encoder(_ width: Int, _ height: Int) throws -> VTCompressionSession {
        var created: VTCompressionSession?
        VTCompressionSessionCreate(
            allocator: nil, width: Int32(width), height: Int32(height), codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil, imageBufferAttributes: nil, compressedDataAllocator: nil,
            outputCallback: nil, refcon: nil, compressionSessionOut: &created)
        // About 6 Mbit/s for 1080p.
        let rate = min(25_000_000, max(2_000_000, width * height * 3))
        let settings: [CFString: Any] = [
            kVTCompressionPropertyKey_RealTime: true,
            kVTCompressionPropertyKey_AllowFrameReordering: false,
            kVTCompressionPropertyKey_ProfileLevel: kVTProfileLevel_H264_High_AutoLevel,
            kVTCompressionPropertyKey_AverageBitRate: rate]
        guard let created, VTSessionSetProperties(created, propertyDictionary: settings as CFDictionary) == noErr
        else { throw Refusal("STREAM_FAILED") }
        return created
    }

    /// The system sends nothing while the picture is still. Repeat it, so a new
    /// viewer can start and a manager can tell a still picture from a stall.
    func idle() {
        let now = CMClockGetTime(CMClockGetHostTimeClock())
        if let last, (now - encoded).seconds >= 0.75 { encode(last, at: now) }
    }

    func encode(_ image: CVPixelBuffer, at time: CMTime) {
        guard let encoder else { return }
        last = image
        // A repeated picture can be newer than the one that follows it.
        encoded = max(time, encoded + CMTime(value: 1, timescale: 1000))
        // The encoder's own keyframe interval does not hold for a still picture.
        let due = (encoded - keyed).seconds >= 2
        if due { keyed = encoded }
        VTCompressionSessionEncodeFrame(
            encoder, imageBuffer: image, presentationTimeStamp: encoded, duration: .invalid,
            frameProperties: [kVTEncodeFrameOptionKey_ForceKeyFrame: due] as CFDictionary, infoFlagsOut: nil
        ) { [weak self] status, _, sample in
            if status == noErr, let sample { self?.deliver(sample) }
        }
    }

    func deliver(_ sample: CMSampleBuffer) {
        guard let format = sample.formatDescription, var units = try? sample.dataBuffer?.dataBytes() else { return }
        let start: [UInt8] = [0, 0, 0, 1]
        // The encoder puts a four-byte length before each unit. Replace it with a start code.
        var at = units.startIndex
        while at + 4 <= units.endIndex {
            let length = units[at..<at + 4].reduce(0) { $0 << 8 | Int($1) }
            units.replaceSubrange(at..<at + 4, with: start)
            at += 4 + length
        }
        let info = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[CFString: Any]]
        let keyframe = info?.first?[kCMSampleAttachmentKey_NotSync] as? Bool != true
        if keyframe {
            var parameters = Data()
            for index in 0..<2 {
                var bytes: UnsafePointer<UInt8>?
                var count = 0
                guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    format, parameterSetIndex: index, parameterSetPointerOut: &bytes, parameterSetSizeOut: &count,
                    parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr, let bytes else { return }
                parameters.append(contentsOf: start)
                parameters.append(bytes, count: count)
            }
            units = parameters + units
        }
        let size = CMVideoFormatDescriptionGetDimensions(format)
        // Without a reader, nothing may keep capturing.
        guard Media.send(.video, stream: id, width: size.width, height: size.height, keyframe: keyframe,
                         time: (sample.presentationTimeStamp - base).seconds, units) else { return halt() }
        if keyframe { pictures.async { self.announce() } }
    }

    /// Once only. The main run loop can wait for a request for hours.
    func announce() {
        guard !announced else { return }
        announced = true
        DispatchQueue.main.async { self.began = true }
    }

    // MARK: Sound

    /// Microphones differ in rate and channels, so convert everything to one format.
    func sound(_ sample: CMSampleBuffer, _ kind: Media.Kind) {
        guard let description = sample.formatDescription, sample.numSamples > 0 else { return }
        let native = AVAudioFormat(cmAudioFormatDescription: description)
        if converters[kind]?.inputFormat != native {
            converters[kind] = AVAudioConverter(from: native, to: Self.format)
            // Play one channel on both sides.
            if native.channelCount == 1 { converters[kind]?.channelMap = [0, 0] }
        }
        guard let converter = converters[kind] else { return }
        let capacity = Double(sample.numSamples) * Self.format.sampleRate / native.sampleRate + 64
        let converted: Data? = try? sample.withAudioBufferList { list, _ in
            guard let input = AVAudioPCMBuffer(pcmFormat: native, bufferListNoCopy: list.unsafePointer),
                  let output = AVAudioPCMBuffer(pcmFormat: Self.format, frameCapacity: AVAudioFrameCount(capacity))
            else { return nil }
            var used = false
            converter.convert(to: output, error: nil) { _, status in
                status.pointee = used ? .noDataNow : .haveData
                defer { used = true }
                return used ? nil : input
            }
            guard output.frameLength > 0, let samples = output.int16ChannelData else { return nil }
            return Data(bytes: samples[0], count: Int(output.frameLength) * 4)
        }
        if let converted,
           !Media.send(kind, stream: id, time: (sample.presentationTimeStamp - base).seconds, converted) {
            halt()
        }
    }
}
