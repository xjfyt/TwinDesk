// Compiled into the pinned Full KVM manager, not the desktop or the Agent.
// A Rust enrollment contains no Windows password. Only the elevated setup
// process can complete it, for the same Windows user that started the flow.
using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;

namespace TwinDesk.FullKvm
{
    static class Enrollment
    {
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        struct Prompt
        {
            public int size;
            public IntPtr parent;
            public string message, caption;
            public IntPtr banner;
        }

        [DllImport("credui.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
        static extern int CredUIPromptForCredentialsW(ref Prompt prompt, string target,
            IntPtr reserved, int error, StringBuilder user, int userSize,
            [Out] char[] password, int capacity, ref bool save, int flags);

        public static Dictionary<string, object> Read(string stage)
        {
            byte[] plain;
            using (FileStream file = File.OpenRead(stage))
            {
                if (file.Length < 1 || file.Length > 8192) return null;
                byte[] sealedData = new BinaryReader(file).ReadBytes((int)file.Length);
                plain = ProtectedData.Unprotect(sealedData, null, DataProtectionScope.CurrentUser);
            }
            Dictionary<string, object> data;
            try { data = Win.Json.DeserializeObject(Encoding.UTF8.GetString(plain)) as Dictionary<string, object>; }
            finally { Array.Clear(plain, 0, plain.Length); }
            if (data == null || data.ContainsKey("password") || !Environment.UserInteractive ||
                (string)data["user"] != Environment.UserName || (string)data["kind"] != "mac" ||
                !UnlockCrypto.Verify((string)data["pub"], Environment.UserName,
                    (string)data["nonce"], (string)data["sig"])) return null;
            long expires = Convert.ToInt64(data["expires"]);
            if (DateTimeOffset.UtcNow.ToUnixTimeSeconds() >= expires) return null;
            data["domain"] = Environment.UserDomainName;
            string account = Environment.UserDomainName + "\\" + Environment.UserName;
            Prompt prompt = new Prompt();
            prompt.size = Marshal.SizeOf(typeof(Prompt));
            prompt.caption = "TwinDesk Rust · 登记 Touch ID";
            prompt.message = "允许配对的 Mac 使用 Touch ID 解锁 " + account +
                "。请输入该账户的 Windows 密码（不是 PIN）。密钥指纹：" +
                UnlockCrypto.Fingerprint((string)data["pub"]);
            StringBuilder name = new StringBuilder(account, 514);
            char[] password = new char[257];
            bool save = false;
            const int DoNotPersist = 2, AlwaysShow = 128, Generic = 0x40000, KeepUser = 0x100000;
            try
            {
                if (CredUIPromptForCredentialsW(ref prompt, "TwinDesk Rust", IntPtr.Zero,
                    0, name, name.Capacity, password, password.Length, ref save,
                    DoNotPersist | AlwaysShow | Generic | KeepUser) != 0 ||
                    name.ToString() != account || DateTimeOffset.UtcNow.ToUnixTimeSeconds() >= expires ||
                    !File.Exists(stage)) return null;
                int length = Array.IndexOf(password, '\0');
                if (length <= 0) return null;
                // Consumed immediately by upstream UnlockSetup.Add. Its
                // LogonUser check precedes vault creation and registration.
                data["password"] = new string(password, 0, length);
                return data;
            }
            finally { Array.Clear(password, 0, password.Length); }
        }
    }
}
