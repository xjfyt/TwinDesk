// TwinDesk. GPL-3.0, see LICENSE.
// Compiled only into the isolated desktop and MULTI/FULLKVM test executables.
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;

namespace MacShare
{
    static class KeyboardStub
    {
        // Build hosts can pause a test for longer than the repeat guard.
        public static int TickCount;

        public static IntPtr CallNextHookEx(IntPtr hook, int code, IntPtr msg, IntPtr data)
        {
            return IntPtr.Zero;
        }

        public static int Reject;
        public static readonly List<Native.KEYBDINPUT> Sent = new List<Native.KEYBDINPUT>();
        public static List<Native.MOUSEINPUT> MouseSent;
        public static uint SendInput(uint count, Native.INPUT[] keys, int size)
        {
            if (count != 1) throw new Exception("Unexpected batch");
            if (keys[0].type == Native.INPUT_KEYBOARD) Sent.Add(keys[0].u.ki);
            else if (MouseSent != null && keys[0].type == Native.INPUT_MOUSE) MouseSent.Add(keys[0].u.mi);
            else throw new Exception("Unexpected injection");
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
                string field = ev.ContainsKey("code") ? "code" : ev.ContainsKey("b") ? "b" :
                    ev.ContainsKey("mode") ? "mode" : "flags";
                trace.Add(ev["t"] + " " + ev[field]);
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
            c.DoubleTapMs = 10000;
            c.Begin(false, true);
            Check(Native.MARK == new IntPtr(0x4D530000), "update the Rust send_paste marker");
            Check(c.Local(LeftCtrl, 0x1D, true, Native.LLKHF_INJECTED, true), "own injection");
            Check(c.LocalCrossingBits() == 0, "own injection counted");
            Check(!c.Local(LeftCtrl, 0x1D, true) && !c.Local(0x43, 0x2E, true), "remote shortcut");
            Check(!c.Local(0x43, 0x2E, false) && !c.Local(LeftCtrl, 0x1D, false), "remote shortcut up");
            Check(String.Join(",", trace) == "k.kd ControlLeft,k.kd KeyC,k.ku KeyC,k.ku ControlLeft",
                "hotkey chord order");
            Check(!c.Local(LeftCtrl, 0x1D, true) && !c.Local(LeftCtrl, 0x1D, false) &&
                  c.Capturing && trace.Count == 4, "shortcut counted as a tap");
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

        static readonly uint[] modifierVks = { LeftCtrl, RightCtrl, 0x5B, 0x5C, 0xA4, 0xA5, 0xA0, 0xA1 };
        static readonly uint[] modifierScans = { 0x1D, 0x1D, 0x5B, 0x5C, 0x38, 0x38, 0x2A, 0x36 };
        static readonly uint[] modifierFlags = { 0, 1, 1, 1, 0, 1, 0, 0 };

        bool LocalModifier(int i, bool down)
        {
            return Local(modifierVks[i], modifierScans[i], down, modifierFlags[i]);
        }

        static void OverlappingHotkeys()
        {
            string[] names = { "ControlLeft", "ControlRight", "MetaLeft", "MetaRight",
                               "AltLeft", "AltRight", "ShiftLeft", "ShiftRight" };
            for (int first = 0; first < names.Length; first++)
            {
                int second = first ^ 1;
                for (int order = 0; order < 2; order++)
                {
                    int released = first ^ order, held = released ^ 1;
                    var trace = new List<string>();
                    var c = Recording(trace);
                    c.HotkeyVks = new HashSet<uint> { modifierVks[first], modifierVks[second] };
                    c.DoubleTapMs = 10000;
                    c.Begin(false, true);
                    Check(!c.LocalModifier(first, true) && !c.LocalModifier(second, true) &&
                          !c.LocalModifier(second, true) && !c.LocalModifier(released, false),
                          "overlapping hotkey leaked");
                    Check(trace.Count == 0, "pending tap sent without a shortcut");
                    Check(!c.Local(0x43, 0x2E, true) && !c.Local(0x43, 0x2E, false) &&
                          !c.LocalModifier(held, false), "shortcut leaked");
                    Check(String.Join(",", trace) == "k.kd " + names[held] + ",k.kd KeyC,k.ku KeyC,k.ku " + names[held],
                          "lost held side: " + names[held] + " / " + String.Join(",", trace));

                    // A shortcut is not half of a double tap. Two clean taps on
                    // alternating sides still return, even after overlapping keys.
                    trace.Clear();
                    Check(!c.LocalModifier(first, true) && !c.LocalModifier(first, false) &&
                          c.Capturing && trace.Count == 0, "shortcut armed a double tap");
                    Check(!c.LocalModifier(second, true) && !c.LocalModifier(second, false) &&
                          !c.Capturing && String.Join(",", trace) == "hotkey", "alternating taps");
                }
            }
        }

        // Feed the hook directly. Never park the host pointer or install a hook.
        void LocalMouse(int msg, uint mouseData = 0)
        {
            var mouse = new Native.MSLLHOOKSTRUCT { mouseData = mouseData };
            IntPtr data = Marshal.AllocHGlobal(Marshal.SizeOf(mouse));
            try
            {
                Marshal.StructureToPtr(mouse, data, false);
                capMouse = true;
                Check(MouseHook(0, (IntPtr)msg, data) != IntPtr.Zero, "mouse event leaked");
            }
            finally { capMouse = false; Marshal.FreeHGlobal(data); }
        }

        static void HotkeyClick()
        {
            var trace = new List<string>();
            var c = Recording(trace);
            c.HotkeyVks = new HashSet<uint> { LeftCtrl, RightCtrl };
            c.DoubleTapMs = 10000;
            c.Begin(false, true);
            Check(!c.LocalModifier(0, true) && !c.LocalModifier(0, false), "initial tap");
            Check(!c.LocalModifier(1, true) && !c.LocalModifier(0, true), "both Ctrl presses");
            Check(!c.Local(LeftCtrl, 0x21D, true) && !c.Local(LeftCtrl, 0x21D, false), "AltGr leaked");
            c.LocalMouse(Native.WM_LBUTTONDOWN);
            c.LocalMouse(Native.WM_LBUTTONUP);
            Check(!c.LocalModifier(1, true) && !c.LocalModifier(1, false) && c.Capturing,
                  "overlapping Ctrl triggered return");
            Check(!c.Local(0x43, 0x2E, true) && !c.Local(0x43, 0x2E, false) &&
                  !c.LocalModifier(0, false), "Ctrl+C leaked after click");
            Check(String.Join(",", trace) == "k.kd ControlRight,k.kd ControlLeft,k.md 0,k.mu 0," +
                  "k.ku ControlRight,k.kd KeyC,k.ku KeyC,k.ku ControlLeft", "click order or repeated Ctrl");

            foreach (int msg in new[] { Native.WM_MOUSEWHEEL, Native.WM_MOUSEHWHEEL })
            {
                trace.Clear();
                Check(!c.LocalModifier(1, true) && !c.LocalModifier(1, false), "wheel initial tap");
                Check(!c.LocalModifier(0, true), "wheel modifier leaked");
                c.LocalMouse(msg, 120u << 16);
                c.LocalMouse(msg, 120u << 16);
                Check(!c.LocalModifier(0, false) && c.Capturing, "wheel completed a double tap");
                Check(String.Join(",", trace) == "k.kd ControlLeft,k.wh line,k.wh line,k.ku ControlLeft",
                      "missing or repeated Ctrl before wheel");
            }
        }

        static void ModifierCombinations()
        {
            // Each side of Ctrl, Win, Alt and Shift has two independent choices:
            // press before/after capture, then release before/after returning.
            var c = new Capture(delegate {}) { DoubleTapMs = -1 };
            for (int local = 0; local < 256; local++)
            {
                int side = (local % 4) * 2;
                c.HotkeyVks = new HashSet<uint> { modifierVks[side], modifierVks[side + 1] };
                for (int early = 0; early < 256; early++)
                {
                    for (int i = 0; i < 8; i++)
                        if ((local & (1 << i)) != 0)
                            Check(c.LocalModifier(i, true), "lost local press");
                    c.Begin(false, true);
                    for (int i = 0; i < 8; i++)
                    {
                        bool home = (local & (1 << i)) != 0;
                        if (!home) Check(!c.LocalModifier(i, true), "leaked remote press");
                        Check(c.LocalModifier(i, true) == home, "repeat changed owner");
                    }
                    Check(c.LocalCrossingBits() == 15, "incomplete physical flags");
                    for (int i = 7; i >= 0; i--)
                        if ((early & (1 << i)) != 0)
                            Check(c.LocalModifier(i, false) == ((local & (1 << i)) != 0),
                                "wrong release during capture");
                    if (early % 2 == 0) c.Stop(null, 0);
                    else { c.lastCmd = DateTime.MinValue; c.CheckDeadman(); }
                    Check(!c.Capturing, "stale capture");
                    for (int i = 0; i < 8; i++)
                    {
                        if ((early & (1 << i)) != 0) continue;
                        bool home = (local & (1 << i)) != 0;
                        Check(c.LocalModifier(i, true) == home, "wrong repeat on return");
                        Check(c.LocalModifier(i, false) == home, "wrong release on return");
                    }
                    Check(c.LocalCrossingBits() == 0 && c.heldVks.Count == 0 && c.swallowVks.Count == 0 &&
                          c.swallowSeen.Count == 0 && c.hkPending.Count == 0 && c.hkHeld.Count == 0, "residual keys");
                }
            }
        }

        static void RandomizedHandoffs()
        {
            // Keep one hook alive through the entire run. The reference model
            // remembers only which side received each physical key's first down.
            var c = new Capture(delegate {}) { DoubleTapMs = -1 };
            var random = new Random(1872026);
            bool[] held = new bool[8], home = new bool[8];
            for (int step = 0; step < 1000000; step++)
            {
                int i = random.Next(8);
                switch (random.Next(10))
                {
                    case 0: case 1:
                        if (!c.Capturing) c.Begin(false, true);
                        else if (random.Next(5) == 0) { c.lastCmd = DateTime.MinValue; c.CheckDeadman(); }
                        else c.Stop(null, 0);
                        break;
                    case 2:
                        if (!c.Capturing)
                            c.HotkeyVks = new HashSet<uint> { modifierVks[i], modifierVks[i ^ 1] };
                        break;
                    case 3:
                        uint flags = modifierFlags[i] | Native.LLKHF_INJECTED;
                        Check(c.Local(modifierVks[i], modifierScans[i], true, flags, true) &&
                              c.Local(modifierVks[i], modifierScans[i], false, flags, true), "own injection leaked");
                        break;
                    default:
                        bool down = !held[i] || random.Next(3) == 0;
                        if (!held[i]) home[i] = !c.Capturing;
                        if (c.LocalModifier(i, down) != home[i])
                            throw new Exception("Wrong owner at step " + step + ", VK " + modifierVks[i]);
                        held[i] = down;
                        break;
                }
                int bits = 0;
                for (int j = 0; j < 8; j++) if (held[j]) bits |= BitOf(modifierVks[j]);
                Check(c.LocalCrossingBits() == bits, "modifier state diverged");
            }
            if (c.Capturing) c.Stop(null, 0);
            for (int i = 0; i < 8; i++)
                if (held[i]) Check(c.LocalModifier(i, false) == home[i], "wrong final release");
            Check(c.modDown.Count == 0 && c.heldVks.Count == 0 && c.swallowVks.Count == 0 &&
                  c.swallowSeen.Count == 0, "residual state after randomized handoffs");
        }

        static void SwitchWhileHeld()
        {
            var trace = new List<string>();
            var c = Recording(trace);
            Check(c.Local(LeftCtrl, 0x1D, true), "local before switching twice");
            c.Begin(false, true);
            Check(!c.Local(RightCtrl, 0x1D, true, 1), "first peer press");
            c.Stop(null, 0);
            c.Begin(false, true);
            Check(c.Local(LeftCtrl, 0x1D, false), "lost local up on second peer");
            Check(!c.Local(RightCtrl, 0x1D, false, 1), "first peer up leaked");
            Check(String.Join(",", trace) == "k.kd ControlRight", "second peer got an orphan up");

            Check(!c.Local(LeftCtrl, 0x1D, true), "second peer press");
            c.Stop(null, 0);
            // Model a lost release followed by a new press beyond the helper's
            // 1.5 s repeat guard, without sleeping or changing the system clock.
            KeyboardStub.TickCount += 1600;
            trace.Clear();
            c.Begin(false, true);
            Check(!c.Local(LeftCtrl, 0x1D, true) && !c.Local(LeftCtrl, 0x1D, false),
                "stale modifier claimed a new remote press");
            c.Stop(null, 0);
            Check(String.Join(",", trace) == "k.kd ControlLeft,k.ku ControlLeft" &&
                  c.LocalCrossingBits() == 0 && c.swallowVks.Count == 0, "stale state after switch");
        }

        static void EmergencyReturn()
        {
            var trace = new List<string>();
            var c = Recording(trace);
            Check(c.Local(LeftCtrl, 0x1D, true), "local Ctrl before emergency");
            c.Begin(false, true);
            Check(!c.Local(0xA4, 0x38, true) && !c.Local(0x5B, 0x5B, true, 1) &&
                  !c.Local(0x1B, 1, true), "emergency chord");
            Check(!c.Capturing && trace.Contains("emergency"), "emergency return");
            Check(!c.Local(0x1B, 1, false) && !c.Local(0x5B, 0x5B, false, 1) &&
                  !c.Local(0xA4, 0x38, false) && c.Local(LeftCtrl, 0x1D, false) &&
                  c.LocalCrossingBits() == 0, "emergency release");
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

        static void FailedButtonRelease()
        {
            // Go straight to button delivery to avoid querying the live pointer,
            // window title bars or elevation. SendInput is replaced by the stub.
            var injector = new Injector();
            var sent = KeyboardStub.MouseSent = new List<Native.MOUSEINPUT>();
            uint[] down = { Native.MOUSEEVENTF_LEFTDOWN, Native.MOUSEEVENTF_RIGHTDOWN,
                            Native.MOUSEEVENTF_MIDDLEDOWN, Native.MOUSEEVENTF_XDOWN, Native.MOUSEEVENTF_XDOWN };
            uint[] up = { Native.MOUSEEVENTF_LEFTUP, Native.MOUSEEVENTF_RIGHTUP,
                          Native.MOUSEEVENTF_MIDDLEUP, Native.MOUSEEVENTF_XUP, Native.MOUSEEVENTF_XUP };
            uint[] data = { 0, 0, 0, Native.XBUTTON1, Native.XBUTTON2 };
            for (int b = 0; b < up.Length; b++)
            {
                sent.Clear();
                Check(injector.SendButton(b, true), "mouse press rejected");
                KeyboardStub.Reject = 1;
                injector.Button(b, false);
                injector.ReleaseAll();
                Check(sent.Count == 3 && sent[0].dwFlags == down[b], "missing press or retry");
                for (int i = 0; i < sent.Count; i++)
                    Check((i == 0 || sent[i].dwFlags == up[b]) && sent[i].mouseData == data[b] &&
                          sent[i].dwExtraInfo == Native.MARK, "wrong mouse button or marker");

                sent.Clear();
                injector.SendButton(b, true);
                KeyboardStub.Reject = 4;
                injector.Button(b, false);
                injector.ReleaseAll();
                injector.ReleaseAll();
                injector.ReleaseAll();
                Check(sent.Count == 6 && sent[5].dwFlags == up[b] && sent[5].mouseData == data[b],
                      "rejected mouse up lost or retried after success");

                sent.Clear();
                KeyboardStub.Reject = 1;
                Check(!injector.SendButton(b, true), "rejected mouse down tracked");
                injector.ReleaseAll();
                KeyboardStub.Reject = 1;
                injector.Button(b, false);
                injector.ReleaseAll();
                Check(sent.Count == 2, "retried a mouse button we did not press");
            }
            // The watchdog must report only the successful releases.
            injector.SendButton(0, true);
            injector.SendButton(4, true);
            KeyboardStub.Reject = 2;
            var first = injector.ReleaseButtons();
            var second = injector.ReleaseButtons();
            Check(first.Count == 1 && second.Count == 1 && first[0] != second[0] &&
                  injector.ReleaseButtons().Count == 0, "wrong watchdog release report");
            KeyboardStub.MouseSent = null;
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
                OverlappingHotkeys();
                HotkeyClick();
                RepeatedHandoffs();
                ModifierCombinations();
                SwitchWhileHeld();
                RandomizedHandoffs();
                FailedRelease();
                FailedButtonRelease();
                DeviceCommands();
                EmergencyReturn();
                Console.WriteLine("Windows keyboard tests passed.");
                return 0;
            }
            catch (Exception e) { Console.Error.WriteLine(e); return 1; }
        }
    }
}
