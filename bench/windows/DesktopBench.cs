using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

// The child never executes before assignment to its accounting and cleanup job.
// This class never switches the input desktop. Window titles are matched inside
// that desktop, and only PID membership in this run's job can qualify a window.
public sealed class DesktopBench : IDisposable
{
    const uint FullDesktop = 0x1ff, Suspended = 4, NoConsole = 0x08000000, Unicode = 0x400;
    const int LimitInfo = 9, PidList = 3;
    IntPtr desktop, job, process;
    readonly string desktopName = "NavakBench_" + Guid.NewGuid().ToString("N");
    readonly bool disposableInput;
    readonly IntPtr originalForeground = GetForegroundWindow();
    readonly Stopwatch watch = new Stopwatch();
    public long Now { get { return watch.ElapsedMilliseconds; } }
    public string PrivateDesktopName { get { return desktopName; } }
    public long? VisibleMs, ResponsiveMs;
    public uint MainPid, RootPid;
    public string MainTitle, MainClass;
    public IntPtr Window;

    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
    struct StartInfo {
        public int cb;
        public string reserved, desktop, title;
        public int x,y,xSize,ySize,xChars,yChars,fill,flags;
        public short show, reserved2Size;
        public IntPtr reserved2, input, output, error;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct ProcInfo { public IntPtr process, thread; public uint pid, tid; }
    [StructLayout(LayoutKind.Sequential)]
    struct BasicLimits {
        public long processTime, jobTime;
        public uint flags;
        public UIntPtr minWs, maxWs;
        public uint active;
        public UIntPtr affinity;
        public uint priority, scheduling;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct Limits {
        public BasicLimits basic;
        public ulong a,b,c,d,e,f;
        public UIntPtr p,j,peakP,peakJ;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct Rect { public int l,t,r,b; }
    delegate bool WindowCallback(IntPtr window, IntPtr param);
    [DllImport("user32", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern IntPtr CreateDesktop(string name, IntPtr dev, IntPtr mode, uint flags, uint access, IntPtr sa);
    [DllImport("user32")] static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32",SetLastError=true)] static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32",SetLastError=true)] static extern IntPtr OpenInputDesktop(uint flags,bool inherit,uint access);
    [DllImport("user32",CharSet=CharSet.Unicode,SetLastError=true)] static extern bool GetUserObjectInformation(IntPtr obj,int index,StringBuilder data,int bytes,out int needed);
    static string NameOfDesktop(IntPtr h) {
        var name=new StringBuilder(256); int needed;
        Check(h!=IntPtr.Zero && GetUserObjectInformation(h,2,name,name.Capacity*2,out needed));
        return name.ToString();
    }
    [DllImport("user32")] public static extern int GetSystemMetrics(int index);
    [DllImport("user32")] public static extern uint GetDpiForSystem();
    [DllImport("user32")] static extern bool EnumDesktopWindows(IntPtr desktop, WindowCallback callback, IntPtr param);
    [DllImport("user32")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32")] static extern bool GetClientRect(IntPtr window, out Rect rect);
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32")] static extern IntPtr GetWindow(IntPtr window,uint command);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr window,StringBuilder title,int len);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr window,StringBuilder title,int len);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern IntPtr SendMessageTimeout(IntPtr window,uint msg,IntPtr w,IntPtr l,uint flags,uint timeout,out UIntPtr result);
    [DllImport("user32")] public static extern bool PrintWindow(IntPtr window,IntPtr target,uint flags);
    [DllImport("user32")] static extern bool PostMessage(IntPtr window,uint msg,IntPtr w,IntPtr l);
    [DllImport("user32")] static extern bool GetWindowRect(IntPtr window,out Rect rect);
    public int[] Dimensions() {
        Rect rect;
        Check(GetWindowRect(Window,out rect));
        return new int[]{rect.r-rect.l,rect.b-rect.t};
    }
    T OnDesktop<T>(Func<T> action) {
        T result=default(T);
        Exception error=null;
        var worker=new Thread(delegate() {
            try { Check(SetThreadDesktop(desktop)); result=action(); }
            catch (Exception ex) {error=ex;}
        });
        worker.IsBackground=true; worker.Start(); worker.Join();
        if (error!=null) throw new InvalidOperationException(error.Message,error);
        return result;
    }
    public bool Capture(IntPtr target) {return OnDesktop(delegate {return PrintWindow(Window,target,2);});}
    public sealed class WindowEvidence {public uint pid; public string title, windowClass; public int width,height;}
    public WindowEvidence[] FailureWindows() {
        return OnDesktop(delegate {
            var ids=Pids(); var list=new List<WindowEvidence>(); var fallback=IntPtr.Zero; long largest=0; bool current=false;
            EnumDesktopWindows(desktop,delegate(IntPtr h,IntPtr unused) {
                uint pid; GetWindowThreadProcessId(h,out pid); Rect r;
                if(!ids.Contains(pid)||!IsWindowVisible(h)||!GetWindowRect(h,out r)||r.r<=r.l||r.b<=r.t)return true;
                var title=new StringBuilder(256); var cls=new StringBuilder(256);
                GetWindowText(h,title,title.Capacity); GetClassName(h,cls,cls.Capacity);
                list.Add(new WindowEvidence{pid=pid,title=title.ToString(),windowClass=cls.ToString(),width=r.r-r.l,height=r.b-r.t});
                if(h==Window)current=true;
                long area=(long)(r.r-r.l)*(r.b-r.t); if(area>largest){largest=area;fallback=h;}
                return true;
            },IntPtr.Zero);
            if(!current) Window=fallback;
            return list.ToArray();
        });
    }
    public bool CloseMain() {return OnDesktop(CloseOnDesktop);}
    bool CloseOnDesktop() {
        var pid=MainPid;
        if (Window==IntPtr.Zero || !PostMessage(Window,0x10,IntPtr.Zero,IntPtr.Zero)) return false;
        var deadline=Stopwatch.StartNew();
        while (Pids().Contains(pid) && deadline.ElapsedMilliseconds<3500) Thread.Sleep(50);
        return !Pids().Contains(pid);
    }
    [DllImport("kernel32",CharSet=CharSet.Unicode,SetLastError=true)]
    static extern bool CreateProcess(string exe, StringBuilder cmd,IntPtr psa,IntPtr tsa,bool inherit,uint flags,IntPtr env,string cwd,ref StartInfo si,out ProcInfo pi);
    [DllImport("kernel32",SetLastError=true)] static extern IntPtr CreateJobObject(IntPtr sa,string name);
    [DllImport("kernel32",SetLastError=true)] static extern bool SetInformationJobObject(IntPtr job,int cls,ref Limits limits,int size);
    [DllImport("kernel32",SetLastError=true)] static extern bool AssignProcessToJobObject(IntPtr job,IntPtr process);
    [DllImport("kernel32",SetLastError=true)] static extern bool QueryInformationJobObject(IntPtr job,int cls,IntPtr buf,int len,out int returned);
    [DllImport("kernel32",SetLastError=true)] static extern uint ResumeThread(IntPtr thread);
    [DllImport("kernel32")] static extern bool TerminateProcess(IntPtr process,uint code);
    [DllImport("kernel32")] static extern bool TerminateJobObject(IntPtr job,uint code);
    [DllImport("kernel32")] static extern bool CloseHandle(IntPtr handle);
    [StructLayout(LayoutKind.Sequential)]
    struct Counters {
        public uint cb, faults;
        public UIntPtr peakWs,ws,peakPaged,paged,peakNonPaged,nonPaged,pageFile,peakPageFile,commit,privateWs;
        public ulong sharedCommit;
    }
    [DllImport("kernel32",SetLastError=true)] static extern IntPtr OpenProcess(uint access,bool inherit,uint pid);
    [DllImport("kernel32",SetLastError=true)] static extern bool K32GetProcessMemoryInfo(IntPtr process,ref Counters counters,uint len);
    [DllImport("kernel32",SetLastError=true,CharSet=CharSet.Unicode)] static extern bool QueryFullProcessImageName(IntPtr process,uint flags,StringBuilder name,ref int len);
    public sealed class Row {
        public uint pid;
        public string name;
        public ulong privateWorkingSet,privateCommit,workingSet;
    }
    public Row[] Memory() {
        // Discard a sample when a child exits or appears during the capture.
        var ids=Pids().OrderBy(x=>x).ToArray();
        var rows=new List<Row>();
        foreach (var pid in ids) {
            var h=OpenProcess(0x1000,false,pid); Check(h!=IntPtr.Zero);
            try {
                var c=new Counters { cb=(uint)Marshal.SizeOf(typeof(Counters)), privateWs=new UIntPtr(ulong.MaxValue) };
                Check(K32GetProcessMemoryInfo(h,ref c,c.cb));
                if (c.privateWs.ToUInt64()==ulong.MaxValue || c.privateWs.ToUInt64()>c.ws.ToUInt64())
                    throw new InvalidOperationException("Unavailable or invalid PROCESS_MEMORY_COUNTERS_EX2.");
                int len=32768; var path=new StringBuilder(len); Check(QueryFullProcessImageName(h,0,path,ref len));
                rows.Add(new Row {pid=pid,name=System.IO.Path.GetFileName(path.ToString()),privateWorkingSet=c.privateWs.ToUInt64(),privateCommit=c.commit.ToUInt64(),workingSet=c.ws.ToUInt64()});
            } finally { CloseHandle(h); }
        }
        if (!ids.SequenceEqual(Pids().OrderBy(x=>x))) throw new InvalidOperationException("Process set changed during sample.");
        return rows.ToArray();
    }
    static void Check(bool ok) { if (!ok) throw new Win32Exception(Marshal.GetLastWin32Error()); }
    public void CheckFocus() {
        if(disposableInput) {
            var input=OpenInputDesktop(0,false,1);
            try {if(NameOfDesktop(input)!=desktopName)throw new InvalidOperationException("Runner input desktop changed.");}
            finally {if(input!=IntPtr.Zero)CloseDesktop(input);}
            return;
        }
        if (originalForeground != GetForegroundWindow())
            throw new InvalidOperationException("Input desktop foreground changed: discard the trial.");
    }
    public DesktopBench():this(false) {}
    public DesktopBench(bool diagnosticBreakaway) {
        try {
            disposableInput=Environment.GetEnvironmentVariable("NAVAK_BENCH_RUNNER_DESKTOP")=="input";
            if(disposableInput) {
                if(Environment.GetEnvironmentVariable("RUNNER_ENVIRONMENT")!="github-hosted" ||
                   Environment.GetEnvironmentVariable("GITHUB_ACTIONS")!="true" ||
                   Environment.GetEnvironmentVariable("RUNNER_OS")!="Windows" ||
                   Process.GetCurrentProcess().SessionId==0)throw new InvalidOperationException("A disposable interactive GitHub-hosted Windows session is required.");
                desktop=OpenInputDesktop(0,false,0xc3); // Read, enumerate, create windows and write window objects.
                desktopName=NameOfDesktop(desktop);
                if(!String.Equals(desktopName,"Default",StringComparison.OrdinalIgnoreCase))throw new InvalidOperationException("The ordinary runner desktop is not available.");
            } else {
                if(diagnosticBreakaway)throw new InvalidOperationException("Breakaway control requires a dedicated runner desktop.");
                desktop = CreateDesktop(desktopName,IntPtr.Zero,IntPtr.Zero,0,FullDesktop,IntPtr.Zero);
            }
            Check(desktop != IntPtr.Zero);
            job = CreateJobObject(IntPtr.Zero,null);
            Check(job != IntPtr.Zero);
            var limits = new Limits();
            limits.basic.flags = diagnosticBreakaway ? 0x2800u : 0x2000u; // Explicit breakaway only for unmeasured control.
            Check(SetInformationJobObject(job,LimitInfo,ref limits,Marshal.SizeOf(typeof(Limits))));
        } catch { Dispose(); throw; }
    }
    public void Launch(string exe,string args,string cwd,string[] environment) {
        if (process != IntPtr.Zero) throw new InvalidOperationException("Already launched.");
        Array.Sort(environment,StringComparer.OrdinalIgnoreCase);
        var env = Marshal.StringToHGlobalUni(string.Join("\0",environment) + "\0");
        var si = new StartInfo { cb = Marshal.SizeOf(typeof(StartInfo)), desktop = desktopName };
        var cmd = new StringBuilder("\"" + exe + "\" " + args);
        ProcInfo pi = new ProcInfo();
        try {
            watch.Start();
            Check(CreateProcess(exe,cmd,IntPtr.Zero,IntPtr.Zero,false,Suspended|NoConsole|Unicode,env,cwd,ref si,out pi));
            process = pi.process;
            RootPid = pi.pid;
            Check(AssignProcessToJobObject(job,process));
            Check(ResumeThread(pi.thread) != uint.MaxValue);
        } catch { if (pi.process != IntPtr.Zero) TerminateProcess(pi.process,1); throw; }
        finally { if (pi.thread != IntPtr.Zero) CloseHandle(pi.thread); Marshal.FreeHGlobal(env); }
    }
    public uint[] Pids() {
        for (int n = 32; n <= 65536; n *= 2) {
            int len = 8 + n * IntPtr.Size;
            var buf = Marshal.AllocHGlobal(len);
            try {
                int got;
                if (!QueryInformationJobObject(job,PidList,buf,len,out got)) {
                    if (Marshal.GetLastWin32Error() == 234) continue;
                    Check(false);
                }
                int assigned=Marshal.ReadInt32(buf), count=Marshal.ReadInt32(buf,4);
                if (count != assigned) continue;
                var result=new uint[count];
                for (int i=0;i<count;i++) result[i]=(uint)Marshal.ReadIntPtr(buf,8+i*IntPtr.Size).ToInt64();
                return result;
            } finally { Marshal.FreeHGlobal(buf); }
        }
        throw new InvalidOperationException("Job process list is too large.");
    }
    public void Observe(string expectedTitle,int timeoutMs) {
        OnDesktop(delegate { ObserveOnDesktop(expectedTitle,timeoutMs); return true; });
    }
    void ObserveOnDesktop(string expectedTitle,int timeoutMs) {
        var seen=new HashSet<string>();
        while (Now < timeoutMs && !ResponsiveMs.HasValue) {
            var ids=Pids();
            if (ids.Length==0) throw new InvalidOperationException("Application exited before opening its main window.");
            EnumDesktopWindows(desktop,delegate(IntPtr h,IntPtr unused) {
                uint pid; GetWindowThreadProcessId(h,out pid);
                Rect r;
                if (!ids.Contains(pid) || !IsWindowVisible(h) ||
                    !GetClientRect(h,out r) || r.r-r.l<320 || r.b-r.t<200) return true;
                var title=new StringBuilder(512);
                GetWindowText(h,title,title.Capacity);
                seen.Add(title.ToString());
                if (!title.ToString().Equals(expectedTitle,StringComparison.OrdinalIgnoreCase)) return true;
                if (!VisibleMs.HasValue) VisibleMs=Now;
                UIntPtr result;
                if (SendMessageTimeout(h,0,IntPtr.Zero,IntPtr.Zero,0x22,50,out result)==IntPtr.Zero) return true;
                var cls=new StringBuilder(256); GetClassName(h,cls,cls.Capacity);
                ResponsiveMs=Now; MainPid=pid; MainTitle=title.ToString(); MainClass=cls.ToString(); Window=h;
                return false;
            },IntPtr.Zero);
            if (!ResponsiveMs.HasValue) Thread.Sleep(10);
        }
        if (!ResponsiveMs.HasValue) throw new TimeoutException("No qualifying responsive window. Visible job titles: " + string.Join(" | ",seen));
    }
    public void Dispose() {
        try {
            if (job!=IntPtr.Zero && process!=IntPtr.Zero) {
                Check(TerminateJobObject(job,0));
                var stop=Stopwatch.StartNew();
                while (Pids().Length>0 && stop.ElapsedMilliseconds<5000) Thread.Sleep(10);
                if (Pids().Length!=0) throw new TimeoutException("Job still contains live processes after termination.");
            }
        } finally {
            if (job!=IntPtr.Zero) { CloseHandle(job); job=IntPtr.Zero; }
            if (process!=IntPtr.Zero) { CloseHandle(process); process=IntPtr.Zero; }
            if (desktop!=IntPtr.Zero) { CloseDesktop(desktop); desktop=IntPtr.Zero; }
        }
    }
}
