// TwinDesk — GPL-3.0. One selected source per process. No network or command parser.
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;
using Windows.Graphics.Imaging;
using Windows.Media.Capture;
using Windows.Media.Capture.Frames;
using Windows.Media.MediaProperties;
using Windows.Storage.Streams;

[assembly: AssemblyTitle("TwinDesk")]
[assembly: AssemblyProduct("TwinDesk")]

namespace MacShare
{
    static class Media
    {
        static readonly BinaryWriter Output = new BinaryWriter(Console.OpenStandardOutput());
        const int Block = 3840;
        static void Packet(byte[] bytes)
        {
            Output.Write(bytes.Length);
            Output.Write(bytes);
            Output.Flush();
        }

        [MTAThread]
        static int Main(string[] args)
        {
            try
            {
                if (args[0] == "play") { Wave(false); return 0; }
                RequireUserDesktop();
                // Stop even if the camera stalls or the audio source goes silent.
                new Thread(delegate() {
                    while (true) { Thread.Sleep(500); RequireUserDesktop(); }
                }) { IsBackground = true }.Start();
                // Close on parent death even while the source is silent or blocked.
                new Thread(delegate() {
                    try { Console.OpenStandardInput().ReadByte(); }
                    finally { Environment.Exit(0); }
                }) { IsBackground = true }.Start();
                SetProcessDpiAwarenessContext(new IntPtr(-4));
                switch (args[0])
                {
                    case "list": ListSources(); break;
                    case "screen": case "window": Desktop(args[0] == "window", args[1]); break;
                    case "camera": Camera(); break;
                    case "mic": Wave(true); break;
                    case "sound": Loopback(uint.Parse(args[2])); break;
                    default: return 1;
                }
                return 0;
            }
            catch (Exception) { return 1; }
        }

        delegate bool WindowCallback(IntPtr hwnd, IntPtr arg);
        [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr context);
        [DllImport("user32.dll")] static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
        [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desktop);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        static extern bool GetUserObjectInformation(IntPtr desktop, int index, StringBuilder value, int size, out int needed);
        [DllImport("user32.dll")] static extern bool EnumWindows(WindowCallback callback, IntPtr arg);
        [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
        [DllImport("user32.dll")] static extern bool IsIconic(IntPtr hwnd);
        [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int n);
        [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
        [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr hwnd, IntPtr target, uint flags);
        [DllImport("user32.dll")] static extern IntPtr GetDC(IntPtr hwnd);
        [DllImport("user32.dll")] static extern int ReleaseDC(IntPtr hwnd, IntPtr dc);
        [DllImport("gdi32.dll")] static extern int SetStretchBltMode(IntPtr dc, int mode);
        [DllImport("gdi32.dll")] static extern bool StretchBlt(IntPtr dst, int x, int y, int w, int h, IntPtr src, int left, int top, int width, int height, uint rop);
        [DllImport("user32.dll")] static extern bool GetCursorInfo(ref CursorInfo cursor);
        [DllImport("user32.dll")] static extern bool DrawIconEx(IntPtr dest, int x, int y, IntPtr icon, int width, int height, uint frame, IntPtr brush, uint flags);
        [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
        [StructLayout(LayoutKind.Sequential)] struct CursorInfo { public int Size, Flags; public IntPtr Icon; public Point Point; }

        static void RequireUserDesktop()
        {
            IntPtr desktop = OpenInputDesktop(0, false, 1);
            if (desktop == IntPtr.Zero) Environment.Exit(1);
            try
            {
                var name = new StringBuilder(128);
                int needed;
                if (!GetUserObjectInformation(desktop, 2, name, name.Capacity * 2, out needed) ||
                    !String.Equals(name.ToString(), "Default", StringComparison.OrdinalIgnoreCase)) Environment.Exit(1);
            }
            finally { CloseDesktop(desktop); }
        }

        static void ListSources()
        {
            var rows = new List<object>();
            foreach (var screen in Screen.AllScreens)
            {
                var size = screen.Bounds.Size;
                rows.Add(new { kind = "screen", key = screen.DeviceName,
                    name = screen.DeviceName.Replace(@"\\.\", "") + " · " + size.Width + " × " + size.Height });
            }
            EnumWindows(delegate(IntPtr hwnd, IntPtr arg) {
                var title = new StringBuilder(128);
                uint pid;
                if (IsWindowVisible(hwnd) && !IsIconic(hwnd) && GetWindowText(hwnd, title, 128) > 0 &&
                    GetWindowThreadProcessId(hwnd, out pid) != 0)
                {
                    rows.Add(new { kind = "window", key = hwnd.ToInt64() + "-" + pid,
                        name = title.ToString() });
                }
                return rows.Count < 64;
            }, IntPtr.Zero);
            Packet(Encoding.UTF8.GetBytes(new System.Web.Script.Serialization.JavaScriptSerializer().Serialize(rows)));
        }

        // Never fall back to screen coordinates for a window. Another app may cover it.
        static void Desktop(bool window, string key)
        {
            IntPtr hwnd = IntPtr.Zero;
            uint pid = 0;
            if (window)
            {
                var parts = key.Split('-');
                hwnd = new IntPtr(long.Parse(parts[0]));
                pid = uint.Parse(parts[1]);
            }
            else if (key == "default") key = Screen.PrimaryScreen.DeviceName;
            Bitmap bitmap = null;
            try
            {
                while (true)
                {
                    var timer = Stopwatch.StartNew();
                    Rectangle bounds;
                    if (window)
                    {
                        uint owner;
                        Rect rect;
                        if (!IsWindowVisible(hwnd) || IsIconic(hwnd) || !GetWindowRect(hwnd, out rect) ||
                            GetWindowThreadProcessId(hwnd, out owner) == 0 || owner != pid) return;
                        bounds = Rectangle.FromLTRB(rect.Left, rect.Top, rect.Right, rect.Bottom);
                    }
                    else bounds = Screen.AllScreens.First(s => s.DeviceName == key).Bounds;
                    if (bounds.Width < 1 || bounds.Height < 1 || (long)bounds.Width * bounds.Height > 34000000) return;
                    // Scale a monitor in the blit itself. Do not allocate an
                    // entire 4K/8K RGB backing store for a 720p preview.
                    double scale = window ? 1 : Math.Min(1, Math.Min(1280.0 / bounds.Width, 720.0 / bounds.Height));
                    Size size = new Size(Math.Max(1, (int)(bounds.Width * scale)), Math.Max(1, (int)(bounds.Height * scale)));
                    if (bitmap == null || bitmap.Size != size)
                    {
                        if (bitmap != null) bitmap.Dispose();
                        bitmap = new Bitmap(size.Width, size.Height, PixelFormat.Format32bppRgb);
                    }
                    using (var g = Graphics.FromImage(bitmap))
                    {
                        if (window)
                        {
                            g.Clear(Color.Black);
                            var dc = g.GetHdc();
                            try { if (!PrintWindow(hwnd, dc, 2)) return; }
                            finally { g.ReleaseHdc(dc); }
                            uint owner;
                            if (GetWindowThreadProcessId(hwnd, out owner) == 0 || owner != pid) return;
                        }
                        else
                        {
                            var src = GetDC(IntPtr.Zero);
                            if (src == IntPtr.Zero) return;
                            var dc = g.GetHdc();
                            try
                            {
                                SetStretchBltMode(dc, 4); // HALFTONE
                                if (!StretchBlt(dc, 0, 0, size.Width, size.Height, src, bounds.X, bounds.Y,
                                    bounds.Width, bounds.Height, 0x00CC0020)) return;
                                var cursor = new CursorInfo { Size = Marshal.SizeOf(typeof(CursorInfo)) };
                                if (GetCursorInfo(ref cursor) && cursor.Flags == 1 && bounds.Contains(cursor.Point))
                                {
                                    int pixels = Math.Max(12, (int)(32 * scale));
                                    DrawIconEx(dc, (int)((cursor.Point.X - bounds.X) * scale),
                                        (int)((cursor.Point.Y - bounds.Y) * scale), cursor.Icon, pixels, pixels, 0, IntPtr.Zero, 3);
                                }
                            }
                            finally { g.ReleaseHdc(dc); ReleaseDC(IntPtr.Zero, src); }
                        }
                    }
                    RequireUserDesktop();
                    Send(bitmap);
                    Thread.Sleep(Math.Max(1, 100 - (int)timer.ElapsedMilliseconds));
                }
            }
            finally { if (bitmap != null) bitmap.Dispose(); }
        }

        static readonly ImageCodecInfo Jpeg = ImageCodecInfo.GetImageEncoders().First(c => c.MimeType == "image/jpeg");

        static void Send(Bitmap original)
        {
            double ratio = Math.Min(1, Math.Min(1280.0 / original.Width, 720.0 / original.Height));
            using (var scaled = ratio < 1 ? new Bitmap(Math.Max(1, (int)(original.Width * ratio)),
                                                       Math.Max(1, (int)(original.Height * ratio))) : null)
            {
                if (scaled != null)
                {
                    using (var g = Graphics.FromImage(scaled))
                    {
                        g.InterpolationMode = InterpolationMode.Bilinear;
                        g.DrawImage(original, 0, 0, scaled.Width, scaled.Height);
                    }
                }
                foreach (long quality in new long[] { 68, 35, 16 })
                {
                    using (var buffer = new MemoryStream())
                    using (var options = new EncoderParameters(1))
                    {
                        options.Param[0] = new EncoderParameter(System.Drawing.Imaging.Encoder.Quality, quality);
                        (scaled ?? original).Save(buffer, Jpeg, options);
                        if (buffer.Length <= 360 * 1024) { Packet(buffer.ToArray()); return; }
                    }
                }
            }
        }

        static void Camera()
        {
            using (var capture = new MediaCapture())
            {
                var settings = new MediaCaptureInitializationSettings {
                    StreamingCaptureMode = StreamingCaptureMode.Video,
                    MemoryPreference = MediaCaptureMemoryPreference.Cpu,
                    SharingMode = MediaCaptureSharingMode.SharedReadOnly
                };
                capture.InitializeAsync(settings).AsTask().GetAwaiter().GetResult();
                var source = capture.FrameSources.Values.First(s => s.Info.SourceKind == MediaFrameSourceKind.Color);
                using (var reader = capture.CreateFrameReaderAsync(source, MediaEncodingSubtypes.Bgra8).AsTask().GetAwaiter().GetResult())
                {
                    if (reader.StartAsync().AsTask().GetAwaiter().GetResult() != MediaFrameReaderStartStatus.Success) return;
                    var watch = Stopwatch.StartNew();
                    while (watch.ElapsedMilliseconds < 8000)
                    {
                        Thread.Sleep(100);
                        using (var frame = reader.TryAcquireLatestFrame())
                        {
                            if (frame == null || frame.VideoMediaFrame == null) continue;
                            using (var src = frame.VideoMediaFrame.SoftwareBitmap)
                            {
                                if (src == null || src.PixelWidth * (long)src.PixelHeight > 16000000) return;
                                using (var b = new Bitmap(src.PixelWidth, src.PixelHeight, PixelFormat.Format32bppRgb))
                                {
                                    var buffer = new Windows.Storage.Streams.Buffer((uint)(src.PixelWidth * src.PixelHeight * 4));
                                    src.CopyToBuffer(buffer);
                                    var bytes = new byte[buffer.Length];
                                    using (var data = DataReader.FromBuffer(buffer)) data.ReadBytes(bytes);
                                    var bits = b.LockBits(new Rectangle(Point.Empty, b.Size), ImageLockMode.WriteOnly, b.PixelFormat);
                                    try { Marshal.Copy(bytes, 0, bits.Scan0, bytes.Length); }
                                    finally { b.UnlockBits(bits); }
                                    Send(b);
                                    watch.Restart();
                                }
                            }
                        }
                    }
                }
            }
        }

        static void Loopback(uint parent)
        {
            var reply = new Dictionary<string, object>();
            SoundCapture.Dispatch(new Dictionary<string, object> { { "on", true }, { "pid", parent } }, reply);
            using (var pipe = new NamedPipeClientStream(".", Path.GetFileName((string)reply["pipe"]), PipeDirection.In))
            {
                pipe.Connect(3000);
                var input = new BinaryReader(pipe);
                var samples = new float[Block / 2];
                var pcm = new short[Block / 2];
                var bytes = new byte[Block];
                while (true)
                {
                    var packet = input.ReadBytes(Block * 2);
                    if (packet.Length != Block * 2) return;
                    System.Buffer.BlockCopy(packet, 0, samples, 0, packet.Length);
                    for (int i = 0; i < samples.Length; i++) pcm[i] = (short)(samples[i] * 32768f);
                    System.Buffer.BlockCopy(pcm, 0, bytes, 0, Block);
                    Output.Write(bytes);
                    Output.Flush();
                }
            }
        }

        [StructLayout(LayoutKind.Sequential, Pack = 2)]
        struct Format { public ushort Tag, Channels; public uint Rate, Bytes; public ushort Align, Bits, Extra; }
        [StructLayout(LayoutKind.Sequential)]
        struct Header {
            public IntPtr Data;
            public uint Length, Recorded;
            public IntPtr User;
            public uint Flags, Loops;
            public IntPtr Next, Reserved;
        }
        [DllImport("winmm.dll")] static extern int waveInOpen(out IntPtr handle, int id, ref Format format, IntPtr callback, IntPtr instance, uint flags);
        [DllImport("winmm.dll")] static extern int waveOutOpen(out IntPtr handle, int id, ref Format format, IntPtr callback, IntPtr instance, uint flags);
        [DllImport("winmm.dll")] static extern int waveInStart(IntPtr handle);
        [DllImport("winmm.dll")] static extern int waveInPrepareHeader(IntPtr handle, IntPtr header, int n);
        [DllImport("winmm.dll")] static extern int waveOutPrepareHeader(IntPtr handle, IntPtr header, int n);
        [DllImport("winmm.dll")] static extern int waveInAddBuffer(IntPtr handle, IntPtr header, int n);
        [DllImport("winmm.dll")] static extern int waveOutWrite(IntPtr handle, IntPtr header, int n);

        // Three prepared buffers live exactly as long as this single-stream process.
        static void Wave(bool capture)
        {
            var format = new Format { Tag = 1, Channels = 2, Rate = 48000, Bytes = 192000, Align = 4, Bits = 16 };
            IntPtr handle;
            var zero = IntPtr.Zero;
            using (var ready = new AutoResetEvent(false))
            {
                var signal = ready.SafeWaitHandle.DangerousGetHandle();
                if ((capture ? waveInOpen(out handle, -1, ref format, signal, zero, 0x50000)
                    : waveOutOpen(out handle, -1, ref format, signal, zero, 0x50000)) != 0) return;
                int n = Marshal.SizeOf(typeof(Header));
                int offset = Marshal.OffsetOf(typeof(Header), "Flags").ToInt32();
                var ring = new IntPtr[3];
                var bytes = new byte[Block];
                var input = new BinaryReader(Console.OpenStandardInput());
                for (int i = 0; i < ring.Length; i++)
                {
                    var p = ring[i] = Marshal.AllocHGlobal(n + Block);
                    Marshal.StructureToPtr(new Header { Data = p + n, Length = Block }, p, false);
                    if ((capture ? waveInPrepareHeader(handle, p, n) : waveOutPrepareHeader(handle, p, n)) != 0) return;
                    if (capture && waveInAddBuffer(handle, p, n) != 0) return;
                }
                if (capture && waveInStart(handle) != 0) return;
                for (int slot = 0; ; slot = (slot + 1) % ring.Length)
                {
                    var p = ring[slot];
                    while ((Marshal.ReadInt32(p, offset) & 16) != 0)
                        if (!ready.WaitOne(3000)) return;
                    if (capture)
                    {
                        Marshal.Copy(p + n, bytes, 0, Block);
                        if (waveInAddBuffer(handle, p, n) != 0) return;
                        Output.Write(bytes);
                        Output.Flush();
                    }
                    else
                    {
                        bytes = input.ReadBytes(Block);
                        if (bytes.Length != Block) return;
                        Marshal.Copy(bytes, 0, p + n, Block);
                        if (waveOutWrite(handle, p, n) != 0) return;
                    }
                }
            }
        }
    }
}
