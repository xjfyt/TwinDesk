// TwinDesk. GPL-3.0, see LICENSE.
// Compiled only into the isolated desktop and MULTI/FULLKVM test executables.
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace MacShare
{
    static class KeyboardStub
    {
        public static IntPtr CallNextHookEx(IntPtr hook, int code, IntPtr msg, IntPtr data)
        {
            return IntPtr.Zero;
        }

        public static int Reject;
        public static readonly List<Native.KEYBDINPUT> Sent = new List<Native.KEYBDINPUT>();
        public static uint SendInput(uint count, Native.INPUT[] keys, int size)
        {
            if (count != 1 || keys[0].type != Native.INPUT_KEYBOARD)
                throw new Exception("Unexpected injection");
            Sent.Add(keys[0].u.ki);
            if (Reject == 0) return 1;
            Reject--;
            return 0;
        }
    }

    partial class Capture
    {
        const uint LeftCtrl = 0xA2, RightCtrl = 0xA3;
        static void Check(bool ok, string detail)
        {
            if (!ok) throw new Exception(detail);
        }

        // Never call Start(). Begin(false, true) leaves the real cursor alone.
        bool Local(uint vk, uint scan, bool down, uint flags = 0, bool own = false)
        {
            Native.KBDLLHOOKSTRUCT key = new Native.KBDLLHOOKSTRUCT {
                vkCode = vk, scanCode = scan, flags = flags,
                dwExtraInfo = own ? Native.MARK : IntPtr.Zero
            };
            int msg = down ? Native.WM_KEYDOWN : Native.WM_KEYUP;
            if (vk == 0xA4 || vk == 0xA5) msg = down ? Native.WM_SYSKEYDOWN : Native.WM_SYSKEYUP;
            IntPtr data = Marshal.AllocHGlobal(Marshal.SizeOf(key));
            try
            {
                Marshal.StructureToPtr(key, data, false);
                return KeyHook(0, (IntPtr)msg, data) == IntPtr.Zero;
            }
            finally { Marshal.FreeHGlobal(data); }
        }

        static Capture Recording(List<string> trace)
        {
            return new Capture(delegate(Dictionary<string, object> message) {
                if ((string)message["event"] != "ev") { trace.Add((string)message["event"]); return; }
                var ev = (Dictionary<string, object>)message["ev"];
                trace.Add(ev["t"] + " " + (ev.ContainsKey("code") ? ev["code"] : ev["flags"]));
            });
        }

        static void Crossing(uint vk, uint scan, uint flags)
        {
            var trace = new List<string>();
            var c = Recording(trace);
            c.DoubleTapMs = -1; // two independent crossings, including the default hotkey
            string name = "VK " + vk.ToString("X");
            Check(c.Local(vk, scan, true, flags), name + " local down");
            c.Begin(false, true);
            Check(c.Local(vk, scan, false, flags), name + " lost local up during capture");
            Check(trace.Count == 0 && c.LocalCrossingBits() == 0, name + " orphan remote release");
            c.Stop(null, 0);
            Check(c.Local(vk, scan, true, flags), name + " second local down");
            c.Begin(false, true);
            Check(c.Local(vk, scan, true, flags), name + " repeat changed owner");
            c.Stop(null, 0);
            Check(c.Local(vk, scan, false, flags) && trace.Count == 0, name + " lost up after return");
        }

        static void Ownership()
        {
            var trace = new List<string>();
            var c = Recording(trace);
            c.Begin(false, true);
            Check(c.Local(LeftCtrl, 0x1D, false), "key held before helper startup");
            c.Stop(null, 0);
            c.Local(LeftCtrl, 0x1D, true);
            c.Begin(false, true);
            c.capMouse = true;
            c.WatchCrossingFlags();
            Check(!c.Local(RightCtrl, 0x1D, true, 1), "remote down leaked");
            Check(c.Local(LeftCtrl, 0x1D, false), "simultaneous local and remote Ctrl");
            Check(!c.Local(RightCtrl, 0x1D, false, 1), "remote up leaked");
            Check(String.Join(",", trace) == "k.mod 2,k.kd ControlRight,k.mod 0,k.ku ControlRight",
                "modifier snapshot order: " + String.Join(",", trace));
            c.capMouse = false;
            Check(!c.Local(LeftCtrl, 0x1D, true), "remote press");
            c.Stop(null, 0);
            Check(!c.Local(LeftCtrl, 0x1D, false), "remote release leaked after stop");
            Check(c.Local(LeftCtrl, 0x1D, true) && c.Local(LeftCtrl, 0x1D, false), "fresh local Ctrl");
        }

        static void SyntheticCtrl()
        {
            var trace = new List<string>();
            var c = Recording(trace);
            c.pad = new Touchpad(c.OnGesture);
            c.Local(LeftCtrl, 0x1D, true);
            c.Begin(false, true);
            c.pad.Pinching = true;
            Check(!c.Local(LeftCtrl, 0x1D, true, Native.LLKHF_INJECTED), "pinch press");
            Check(c.Local(LeftCtrl, 0x1D, false), "pinch swallowed physical up");
            c.Stop(null, 0);
            Check(!c.Local(LeftCtrl, 0x1D, false, Native.LLKHF_INJECTED), "pinch release leaked");
            c.Begin(false, true);
            Check(!c.Local(LeftCtrl, 0x1D, true, Native.LLKHF_INJECTED), "second pinch");
            c.Stop(null, 0);
            c.pad.Pinching = false;
            Check(c.Local(LeftCtrl, 0x1D, true, Native.LLKHF_INJECTED) &&
                  c.Local(LeftCtrl, 0x1D, false, Native.LLKHF_INJECTED), "stale pinch ate next injected up");
            Check(c.Local(LeftCtrl, 0x21D, true), "local AltGr");
            c.Begin(false, true);
            Check(!c.Local(LeftCtrl, 0x1D, true), "AltGr claimed real Ctrl");
            Check(c.Local(LeftCtrl, 0x21D, false), "local AltGr release");
            Check(c.LocalCrossingBits() == 2, "AltGr cleared real Ctrl");
            Check(!c.Local(LeftCtrl, 0x1D, false), "remote Ctrl release");
            Check(!c.Local(LeftCtrl, 0x21D, true), "remote AltGr");
            c.Stop(null, 0);
            Check(!c.Local(LeftCtrl, 0x21D, false), "remote AltGr release leaked");
            Check(String.Join(",", trace) == "k.kd ControlLeft,k.ku ControlLeft", "unexpected synthetic keys");
        }

        static void Hotkey()
        {
            var trace = new List<string>();
            var c = Recording(trace);
            c.HotkeyVks = new HashSet<uint> { LeftCtrl };
            c.Begin(false, true);
            Check(c.Local(LeftCtrl, 0x1D, true, Native.LLKHF_INJECTED, true), "own injection");
            Check(c.LocalCrossingBits() == 0, "own injection counted");
            Check(!c.Local(LeftCtrl, 0x1D, true) && !c.Local(0x43, 0x2E, true), "remote shortcut");
            Check(!c.Local(0x43, 0x2E, false) && !c.Local(LeftCtrl, 0x1D, false), "remote shortcut up");
            Check(String.Join(",", trace) == "k.kd ControlLeft,k.kd KeyC,k.ku KeyC,k.ku ControlLeft",
                "hotkey chord order");
            c = Recording(trace);
            trace.Clear();
            c.DoubleTapMs = 10000;
            c.Begin(false, true);
            for (int i = 0; i < 2; i++)
                Check(!c.Local(0xA5, 0x38, true, 1) && !c.Local(0xA5, 0x38, false, 1), "hotkey tap leaked");
            Check(!c.Capturing && String.Join(",", trace) == "hotkey", "double-tap return");
            c = Recording(trace);
            trace.Clear();
            c.HotkeyVks = new HashSet<uint> { LeftCtrl, RightCtrl };
            c.Begin(false, true);
            Check(!c.Local(LeftCtrl, 0x1D, true) && !c.Local(RightCtrl, 0x1D, true, 1), "two pending taps");
            Check(!c.Local(LeftCtrl, 0x1D, false), "overlapping hotkey up leaked");
            c.Stop(null, 0);
            Check(!c.Local(RightCtrl, 0x1D, false, 1) && trace.Count == 0, "pending tap leaked on return");
        }

        static void RepeatedHandoffs()
        {
            var trace = new List<string>();
            var c = Recording(trace);
            for (int i = 0; i < 10000; i++)
            {
                trace.Clear();
                Check(c.Local(LeftCtrl, 0x1D, true), "lost home press");
                c.Begin(false, true);
                c.capMouse = true;
                // Release either before or after the peer accepts capture.
                if (i % 2 == 0) c.WatchCrossingFlags();
                Check(c.Local(LeftCtrl, 0x1D, false), "lost home release");
                if (i % 2 != 0) c.WatchCrossingFlags();
                Check(String.Join(",", trace) == (i % 2 == 0 ? "k.mod 2,k.mod 0" : "k.mod 0"),
                    "stale modifiers after acceptance");
                c.capMouse = false;
                Check(!c.Local(LeftCtrl, 0x1D, true), "lost remote press");
                if (i % 3 == 0) c.Stop(null, 0);
                Check(!c.Local(LeftCtrl, 0x1D, false), "leaked remote release");
                if (c.Capturing) c.Stop(null, 0);
                Check(c.LocalCrossingBits() == 0 && c.heldVks.Count == 0 &&
                      c.swallowVks.Count == 0 && c.swallowSeen.Count == 0, "state left on return");
            }
        }

        static void FailedRelease()
        {
            var injector = new Injector();
            var sent = KeyboardStub.Sent;
            injector.Key("ControlRight", true);
            KeyboardStub.Reject = 1;
            injector.Key("ControlRight", false);
            Check(sent.Count == 3 && (sent[2].dwFlags & 3) == 3, "missing immediate retry");
            injector.ReleaseAll();
            Check(sent.Count == 3, "retried successful release");
            sent.Clear();
            injector.Key("ControlRight", true);
            KeyboardStub.Reject = 4;
            injector.Key("ControlRight", false);
            injector.ReleaseAll();
            injector.ReleaseAll();
            injector.ReleaseAll();
            Check(sent.Count == 6, "retry failed up until first success");
            Check(sent[5].wScan == 0x1D && (sent[5].dwFlags & 3) == 3, "wrong side or direction");
            KeyboardStub.Reject = 1;
            injector.Key("ControlLeft", true);
            injector.ReleaseAll();
            Check(sent.Count == 7, "failed down claimed a local key");
        }

        static void DeviceCommands()
        {
            // Validate the device pipe without executing any of its actions.
            var cmd = new Dictionary<string, object>();
            foreach (string name in new[] { "capture", "inject", "kvmConfig", "releaseAll", "deckAppOpen", "deckVolume", "deckSys" })
                Check(!Program.DeviceCommand(name, cmd), "unexpected device command: " + name);
            foreach (string name in new[] { "deckAudio", "notifWatch", "toastDone" })
                Check(Program.DeviceCommand(name, cmd), "missing device command: " + name);
            cmd["input"] = true;
            Check(!Program.DeviceCommand("deckVolume", cmd), "microphone control");
            cmd["input"] = false;
            Check(Program.DeviceCommand("deckVolume", cmd), "output volume");
            foreach (string action in new[] { "lock", "sleep", "screenoff", "darkmode" })
            {
                cmd["what"] = action;
                Check(Program.DeviceCommand("deckSys", cmd) == (action != "darkmode"), action);
            }
        }

        static int Main()
        {
            try
            {
                Crossing(LeftCtrl, 0x1D, 0); Crossing(RightCtrl, 0x1D, 1);
                Crossing(0xA0, 0x2A, 0); Crossing(0xA1, 0x36, 0);
                Crossing(0xA4, 0x38, 0); Crossing(0xA5, 0x38, 1);
                Crossing(0x5B, 0x5B, 1); Crossing(0x5C, 0x5C, 1);
                Ownership();
                SyntheticCtrl();
                Hotkey();
                RepeatedHandoffs();
                FailedRelease();
                DeviceCommands();
                Console.WriteLine("Windows keyboard tests passed.");
                return 0;
            }
            catch (Exception e) { Console.Error.WriteLine(e); return 1; }
        }
    }
}
