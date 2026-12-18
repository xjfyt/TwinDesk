// TwinDesk — GPL-3.0. Dedicated, unprivileged process for one selected media source.
import Cocoa
import CoreImage
import Metal
import ImageIO
import AVFoundation
import AudioToolbox
import CoreAudio
import ScreenCaptureKit

// Hooks used by the pinned VirtualDisplay.swift and Audio.swift. Neither
// diagnostic messages nor command replies belong on the binary sample pipe.
func log(_ message: String) {}
func emit(_ event: [String: Any]) { exit(1) }

private let output = FileHandle.standardOutput
private func packet(_ data: Data) {
    guard !data.isEmpty, data.count <= 360 * 1024 else { exit(1) }
    var size = UInt32(data.count).littleEndian
    withUnsafeBytes(of: &size) { output.write(Data($0)) }
    output.write(data)
}

func writeSamples(_ bytes: UnsafeRawPointer, _ count: Int) -> Int {
    let samples = bytes.assumingMemoryBound(to: Float.self)
    let pcm = (0 ..< count / 4).map { n -> Int16 in
        let sample = samples[n]
        return sample.isFinite ? Int16(max(-1, min(1, sample)) * 32767) : 0
    }
    pcm.withUnsafeBytes { output.write(Data($0)) }
    return count
}

// Profile codes are shared with the Rust sender policy and Media.cs.
private let frameRates = [3, 6, 10, 10, 15, 2]

private func dimensions(_ width: Int, _ height: Int, tier: Int) -> (Int, Int) {
    let scale = min(1.0, [640.0, 960.0, 1280.0, 1920.0, 960.0, 426.0][tier] / Double(max(1, width)),
                    [360.0, 540.0, 720.0, 1080.0, 540.0, 240.0][tier] / Double(max(1, height)))
    return (max(2, Int(Double(width) * scale) & ~1), max(2, Int(Double(height) * scale) & ~1))
}

private final class MediaVideo: NSObject, SCStreamDelegate, SCStreamOutput,
                                AVCaptureVideoDataOutputSampleBufferDelegate {
    let display = VirtualDisplay()
    let queue = DispatchQueue(label: "org.twindesk.rust.video")
    // Only allocate GPU resources for an actual video stream. List, audio
    // and playback helpers share this executable.
    private lazy var gpu = MTLCreateSystemDefaultDevice().map {
        CIContext(mtlDevice: $0, options: [.cacheIntermediates: false])
    }
    private lazy var cpu = CIContext(options: [.useSoftwareRenderer: true, .cacheIntermediates: false])
    private let color = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
    private let compression = CIImageRepresentationOption(rawValue: kCGImageDestinationLossyCompressionQuality as String)
    let camera = AVCaptureSession()
    var stream: SCStream?
    var last: TimeInterval = 0
    // Profile changes and sample encoding run on the same serial queue.
    var tier = 2
    var displayTier = 2 // main queue only, including setup before capture starts
    var config: SCStreamConfiguration?
    var sourceSize = (0, 0)

    func configure(_ cfg: SCStreamConfiguration) {
        let size = dimensions(sourceSize.0, sourceSize.1, tier: displayTier)
        cfg.width = size.0
        cfg.height = size.1
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(frameRates[displayTier]))
    }

    func adjust(_ next: Int) {
        queue.async { [self] in tier = next }
        DispatchQueue.main.async { [self] in
            displayTier = next
            if let cfg = config, let active = stream {
                configure(cfg)
                active.updateConfiguration(cfg) { _ in }
            }
        }
    }

    func open(_ kind: String, _ key: String) {
        if kind == "extend" {
            display.create(width: 1280, height: 720, hiDPI: false, hz: 60, name: "TwinDesk") { [self] status in
                guard case .success = status, let id = display.displayID else { exit(1) }
                // Only a local "Move & share" choice supplies a window key.
                // Re-check ownership and reject mirrored configurations instead
                // of streaming an existing display's contents accidentally.
                guard CGDisplayMirrorsDisplay(id) == kCGNullDirectDisplay else { exit(1) }
                if key != "default" {
                    let parts = key.split(separator: "-")
                    let bounds = CGDisplayBounds(id)
                    guard parts.count == 2, let wid = Int(parts[0]), let pid = Int(parts[1]),
                          Apps.windows(pids: [pid]).contains(where: { ($0["wid"] as? Int) == wid }),
                          Apps.place(wid: wid, x: bounds.minX + 24, y: bounds.minY + 48) else { exit(1) }
                }
                open("screen", String(id))
            }
            return
        }
        SCShareableContent.getExcludingDesktopWindows(true, onScreenWindowsOnly: true) { [self] content, _ in
            guard let content = content else { exit(1) }
            DispatchQueue.main.async { [self] in
                if kind == "list" { list(content); return }
                let filter: SCContentFilter
                if kind == "window" {
                    guard let window = content.windows.first(where: { self.windowKey($0) == key }) else { exit(1) }
                    filter = SCContentFilter(desktopIndependentWindow: window)
                    sourceSize = (Int(window.frame.width), Int(window.frame.height))
                } else {
                    let id = key == "default" ? CGMainDisplayID() : (UInt32(key) ?? 0)
                    guard let screen = content.displays.first(where: { $0.displayID == id }) else { exit(1) }
                    filter = SCContentFilter(display: screen, excludingWindows: [])
                    sourceSize = (screen.width, screen.height)
                }
                let cfg = SCStreamConfiguration()
                configure(cfg)
                cfg.queueDepth = 3
                cfg.showsCursor = true
                cfg.capturesAudio = false
                let capture = SCStream(filter: filter, configuration: cfg, delegate: self)
                do {
                    try capture.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
                    stream = capture
                    config = cfg
                    capture.startCapture { error in if error != nil { exit(1) } }
                } catch { exit(1) }
            }
        }
    }

    func windowKey(_ window: SCWindow) -> String {
        "\(window.windowID)-\(window.owningApplication?.processID ?? 0)"
    }

    func list(_ content: SCShareableContent) {
        var items = content.displays.map {
            ["kind": "screen", "key": String($0.displayID),
             "name": "Display \($0.displayID) · \($0.width) × \($0.height)"]
        }
        for window in content.windows where window.windowLayer == 0 {
            guard items.count < 64, let title = window.title, !title.isEmpty,
                  let app = window.owningApplication else { continue }
            items.append(["kind": "window", "key": windowKey(window),
                          "name": String("\(app.applicationName) · \(title)".prefix(120))])
        }
        guard let bytes = try? JSONSerialization.data(withJSONObject: items) else { exit(1) }
        packet(bytes)
        exit(0)
    }

    func openCamera() {
        guard let device = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: device),
              camera.canAddInput(input) else { exit(1) }
        camera.addInput(input)
        if camera.canSetSessionPreset(.hd1280x720) { camera.sessionPreset = .hd1280x720 }
        let video = AVCaptureVideoDataOutput()
        video.alwaysDiscardsLateVideoFrames = true
        video.setSampleBufferDelegate(self, queue: queue)
        guard camera.canAddOutput(video) else { exit(1) }
        camera.addOutput(video)
        camera.startRunning()
        if !camera.isRunning { exit(1) }
    }

    func send(_ sample: CMSampleBuffer) {
        guard sample.isValid, let buffer = sample.imageBuffer else { return }
        autoreleasepool {
            let image = CIImage(cvImageBuffer: buffer)
            // Retry an oversized Full HD frame at 720p without changing
            // the stream's negotiated limit or queuing old frames.
            for profile in (tier == 3 ? [3, 2] : [tier]) {
                let (width, height) = dimensions(Int(image.extent.width), Int(image.extent.height), tier: profile)
                let transform = CGAffineTransform(scaleX: CGFloat(width) / image.extent.width,
                                                  y: CGFloat(height) / image.extent.height)
                let scaled = image.transformed(by: transform)
                let bounds = CGRect(x: 0, y: 0, width: width, height: height)
                let quality = [0.42, 0.55, 0.68, 0.70, 0.55, 0.38][profile]
                // Avoid routing every normal frame through CGImage and an
                // AppKit bitmap. Render on CPU if the GPU is unavailable.
                if let context = gpu {
                    if let data = context.jpegRepresentation(of: scaled.cropped(to: bounds), colorSpace: color,
                                                             options: [compression: quality]), !data.isEmpty {
                        if data.count <= 360 * 1024 {
                            packet(data)
                            return
                        }
                    } else {
                        gpu = nil
                    }
                }
                // Reuse a single raster for the bounded lower-quality retries.
                let context = gpu ?? cpu
                guard let cg = context.createCGImage(scaled, from: bounds) else { return }
                let bitmap = NSBitmapImageRep(cgImage: cg)
                for factor in (gpu == nil ? [quality, 0.35, 0.16] : [0.35, 0.16]) {
                    if let data = bitmap.representation(using: .jpeg, properties: [.compressionFactor: factor]),
                       !data.isEmpty, data.count <= 360 * 1024 {
                        packet(data)
                        return
                    }
                }
            }
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) { exit(1) }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen,
              let info = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false)
                  as? [[SCStreamFrameInfo: Any]],
              let code = info.first?[.status] as? Int,
              let status = SCFrameStatus(rawValue: code) else { return }
        if status == .complete { send(sample) }
        if status == .stopped { exit(1) }
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput sample: CMSampleBuffer, from connection: AVCaptureConnection) {
        let now = ProcessInfo.processInfo.systemUptime
        if now - last >= 1.0 / Double(frameRates[tier]) - 0.005 {
            last = now
            send(sample)
        }
    }
}

private let engine = AVAudioEngine()
private let stereo = AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 2)!

// Core Audio enumeration adapted from TwinDesk 3.3.5, Deck.swift
// (C) 2026 inukaasith. The route is per player only; never set the system default.
private func endpoints() -> [(id: AudioDeviceID, uid: String, name: String)] {
    func prop(_ key: AudioObjectPropertySelector,
              _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress(mSelector: key, mScope: scope, mElement: kAudioObjectPropertyElementMain)
    }
    func text(_ device: AudioDeviceID, _ key: AudioObjectPropertySelector) -> String? {
        var address = prop(key)
        var value: Unmanaged<CFString>?
        var bytes = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
        guard AudioObjectGetPropertyData(device, &address, 0, nil, &bytes, &value) == noErr,
              let string = value?.takeRetainedValue() else { return nil }
        return string as String
    }
    let system = AudioObjectID(kAudioObjectSystemObject)
    var property = prop(kAudioHardwarePropertyDevices)
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(system, &property, 0, nil, &size) == noErr,
          size > 0, size <= 65536 else { return [] }
    var ids = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
    guard AudioObjectGetPropertyData(system, &property, 0, nil, &size, &ids) == noErr else { return [] }
    return ids.compactMap { id in
        var streams = prop(kAudioDevicePropertyStreams, kAudioDevicePropertyScopeOutput)
        var count: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(id, &streams, 0, nil, &count) == noErr, count > 0,
              let uid = text(id, kAudioDevicePropertyDeviceUID), !uid.isEmpty,
              let name = text(id, kAudioObjectPropertyName) else { return nil }
        return (id, uid, name)
    }
}

private func play(_ destination: String? = nil) {
    var expected: AudioDeviceID?
    if let destination = destination {
        guard var id = endpoints().first(where: { $0.uid == destination })?.id,
              let unit = engine.outputNode.audioUnit,
              AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice,
                                   kAudioUnitScope_Global, 0, &id,
                                   UInt32(MemoryLayout<AudioDeviceID>.size)) == noErr else { exit(1) }
        expected = id
    }
    let player = AVAudioPlayerNode()
    engine.attach(player)
    engine.connect(player, to: engine.mainMixerNode, format: stereo)
    do { try engine.start() } catch { exit(1) }
    player.play()
    let slots = DispatchSemaphore(value: 3)
    let input = FileHandle.standardInput
    while true {
        if let expected = expected {
            guard let unit = engine.outputNode.audioUnit else { exit(1) }
            var current = AudioDeviceID(0)
            var size = UInt32(MemoryLayout<AudioDeviceID>.size)
            guard AudioUnitGetProperty(unit, kAudioOutputUnitProperty_CurrentDevice,
                                       kAudioUnitScope_Global, 0, &current, &size) == noErr,
                  current == expected else { exit(1) }
        }
        var packet = Data()
        while packet.count < 3840 {
            let next = input.readData(ofLength: 3840 - packet.count)
            if next.isEmpty { exit(0) }
            packet.append(next)
        }
        guard slots.wait(timeout: .now() + 3) == .success,
              let buffer = AVAudioPCMBuffer(pcmFormat: stereo, frameCapacity: 960),
              let channels = buffer.floatChannelData else { exit(1) }
        buffer.frameLength = 960
        packet.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
            let samples = raw.bindMemory(to: Int16.self)
            for n in 0..<960 {
                channels[0][n] = Float(samples[n * 2]) / 32768
                channels[1][n] = Float(samples[n * 2 + 1]) / 32768
            }
        }
        player.scheduleBuffer(buffer, completionHandler: { slots.signal() })
    }
}

private func microphone() {
    let input = engine.inputNode
    let format = input.outputFormat(forBus: 0)
    guard format.sampleRate > 0, format.channelCount > 0,
          let target = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: 2, interleaved: true),
          let converter = AVAudioConverter(from: format, to: target) else { exit(1) }
    let queue = DispatchQueue(label: "org.twindesk.rust.microphone")
    let capacity = DispatchSemaphore(value: 3)
    input.installTap(onBus: 0, bufferSize: 960, format: format) { source, _ in
        guard capacity.wait(timeout: .now()) == .success else { return }
        queue.async {
            defer { capacity.signal() }
            let frames = AVAudioFrameCount(ceil(Double(source.frameLength) * 48000 / format.sampleRate)) + 16
            guard let converted = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: frames) else { return }
            var supplied = false
            var error: NSError?
            let status = converter.convert(to: converted, error: &error) { _, state in
                if supplied { state.pointee = .noDataNow; return nil }
                supplied = true
                state.pointee = .haveData
                return source
            }
            if status == .error { exit(1) }
            let data = converted.audioBufferList.pointee.mBuffers
            if let samples = data.mData { _ = writeSamples(samples, Int(data.mDataByteSize)) }
        }
    }
    do { try engine.start() } catch { exit(1) }
}

let args = CommandLine.arguments
guard args.count >= 2 else { exit(1) }
let kind = args[1]
if kind == "play" { play(); exit(0) }
if kind == "outputs" {
    let items = endpoints().prefix(48).map { ["kind": "mic", "key": $0.uid, "name": $0.name] }
    guard let bytes = try? JSONSerialization.data(withJSONObject: items) else { exit(1) }
    packet(bytes)
    exit(0)
}
if kind == "route-mic", args.count == 3 { play(args[2]); exit(0) }
for name in [NSWorkspace.sessionDidResignActiveNotification, NSWorkspace.screensDidSleepNotification] {
    _ = NSWorkspace.shared.notificationCenter.addObserver(forName: name, object: nil, queue: nil) { _ in exit(1) }
}
// Closing the parent's stdin pipe also ends a quiet or stalled capture.
private let video = MediaVideo()
DispatchQueue.global().async {
    while let tier = FileHandle.standardInput.readData(ofLength: 1).first, Int(tier) < frameRates.count {
        video.adjust(Int(tier))
    }
    exit(0)
}
switch kind {
case "screen", "window", "list", "extend":
    video.open(kind, args.count > 2 ? args[2] : "default")
case "camera", "mic":
    AVCaptureDevice.requestAccess(for: kind == "camera" ? .video : .audio) { allowed in
        guard allowed else { exit(1) }
        if kind == "camera" { video.openCamera() } else { microphone() }
    }
case "sound":
    AudioCapture.shared.set(on: true) { error in if error != nil { exit(1) } }
default:
    exit(1)
}
dispatchMain()
