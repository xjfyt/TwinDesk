// Temporary installer tool. Never install, remove or reconfigure services here.
// Built with the same .NET Framework compiler as the Windows input helper.
using Microsoft.Win32;
using System;
using System.IO;
using System.ServiceProcess;
using System.Threading;
using State = System.ServiceProcess.ServiceControllerStatus;

internal static class UpgradeServices
{
    const string MainName = "TwinDeskFullKvm";
    const string NodeName = "TwinDeskFullKvmNode";
    const string Uninstall = @"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\TwinDesk-Rust-Professional_is1";
    static readonly TimeSpan Timeout = TimeSpan.FromSeconds(15);

    static bool Same(string actual, string expected)
    {
        return string.Equals(actual, expected, StringComparison.OrdinalIgnoreCase);
    }

    static bool Registered(string name, string expected)
    {
        using (var key = Registry.LocalMachine.OpenSubKey(@"SYSTEM\CurrentControlSet\Services\" + name))
        {
            if (key == null) return false;
            string image = key.GetValue("ImagePath", null, RegistryValueOptions.DoNotExpandEnvironmentNames) as string;
            if (!Same(image, expected) || !object.Equals(key.GetValue("Type"), 16))
                throw new InvalidOperationException();
            return true;
        }
    }

    static bool Validate(string folder)
    {
        using (var key = Registry.LocalMachine.OpenSubKey(Uninstall))
        {
            if (key == null || !Same(key.GetValue("Inno Setup: App Path") as string, folder))
                throw new InvalidOperationException();
        }
        var client = Path.Combine(folder, "TwinDesk.exe");
        var manager = Path.Combine(folder, @"windows\fullkvm\bin\twindesk-fullkvm.exe");
        if (!File.Exists(client) || !File.Exists(manager) ||
            !Registered(MainName, "\"" + manager + "\""))
            throw new InvalidOperationException();
        return Registered(NodeName, "\"" + manager + "\" --node \"" + client + "\"");
    }

    // A stopped SCM entry does not guarantee that the agent has finished exiting.
    static bool Released(string folder)
    {
        string[] files = {
            @"windows\fullkvm\bin\twindesk-fullkvm.exe",
            @"windows\fullkvm\bin\TwinDeskUnlock.dll",
            @"windows-helper\bin\macshare-winhelper-agent.exe"
        };
        for (int attempt = 0; attempt < 41; attempt++)
        {
            try
            {
                foreach (var file in files)
                {
                    var path = Path.Combine(folder, file);
                    if (File.Exists(path))
                        using (File.Open(path, FileMode.Open, FileAccess.Write, FileShare.Read)) { }
                }
                return true;
            }
            catch (IOException) { Thread.Sleep(125); }
        }
        return false;
    }

    static int Run(string action, string folder)
    {
        bool hasNode = Validate(folder);
        using (var main = new ServiceController(MainName))
        using (var node = hasNode ? new ServiceController(NodeName) : null)
        {
            if (action == "resume")
            {
                if (main.Status == State.StopPending) main.WaitForStatus(State.Stopped, Timeout);
                if (main.Status == State.Stopped) main.Start();
                main.WaitForStatus(State.Running, Timeout);
                // Only the manager knows when the sign-in screen needs the node.
                return 0;
            }
            if (main.Status == State.Running && main.StartType == ServiceStartMode.Disabled)
                return 1; // Do not stop a service that cannot be restarted.
            if (action == "inspect")
            {
                if (node != null && node.Status != State.Stopped) return 1;
                if (main.Status == State.Stopped) return 0;
                if (main.Status != State.Running || !main.CanStop || main.DependentServices.Length != 0)
                    return 1;
                return 10;
            }
            if (action == "pause")
            {
                if (main.Status != State.Running || !main.CanStop || main.DependentServices.Length != 0 ||
                    (node != null && node.Status != State.Stopped)) return 1;
                main.Stop();
                main.WaitForStatus(State.Stopped, Timeout);
            }
            else if (action != "idle") return 1;
            if (node != null) node.WaitForStatus(State.Stopped, Timeout);
            main.Refresh();
            if (main.Status != State.Stopped || !Released(folder)) return 2;
            main.Refresh();
            if (node != null) node.Refresh();
            return main.Status == State.Stopped && (node == null || node.Status == State.Stopped) ? 0 : 1;
        }
    }

    public static int Main(string[] args)
    {
        try
        {
            if (args.Length == 2) return Run(args[0], args[1]);
        }
        catch (Exception e) { Console.Error.WriteLine(e.GetType().Name); }
        return 1;
    }
}
