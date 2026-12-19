using System;
using System.Diagnostics;
using System.Drawing;
using System.Threading;
using System.Windows.Forms;

internal class Fixture {
    [STAThread]
    static void Main(string[] args) {
        if (args.Length == 1 && args[0] == "--child") {
            byte[] memory = new byte[16 * 1024 * 1024];
            for (int i = 0; i < memory.Length; i += 4096) memory[i] = 31;
            Thread.Sleep(90000);
            GC.KeepAlive(memory);
            return;
        }
        using (Process child = Process.Start(new ProcessStartInfo(
              Application.ExecutablePath,"--child") { UseShellExecute=false, CreateNoWindow=true }))
        using (Form window = new Form {
             Text="Navak benchmark fixture", ClientSize=new Size(500,300), ShowInTaskbar=false })
        {
            window.Controls.Add(new Label { Text="Memory accounting fixture", AutoSize=true });
            Application.Run(window);
        }
    }
}
