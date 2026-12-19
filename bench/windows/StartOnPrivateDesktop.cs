using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Windows.Automation;

internal class StartOnPrivateDesktop {
    [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr window,out uint pid);
    delegate bool Enumerate(IntPtr handle,IntPtr ignored);
    [DllImport("user32")] static extern bool EnumDesktopWindows(IntPtr desktop,Enumerate callback,IntPtr param);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern IntPtr OpenDesktop(string name,uint flags,bool inherit,uint access);
    [DllImport("user32",CharSet=CharSet.Unicode,SetLastError=true)] static extern bool GetUserObjectInformation(IntPtr obj,int index,StringBuilder data,int bytes,out int needed);
    [DllImport("user32")] static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32",SetLastError=true)] static extern IntPtr OpenInputDesktop(uint flags,bool inherit,uint access);
    [DllImport("user32")] static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32",CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr window,StringBuilder text,int count);

    static string DesktopName(IntPtr h,string stage) {
        var name=new StringBuilder(256);int used;
        if(h==IntPtr.Zero || !GetUserObjectInformation(h,2,name,name.Capacity*2,out used))throw new Exception(stage+" desktop unavailable: "+Marshal.GetLastWin32Error());
        return name.ToString();
    }
    static AutomationElement FindUnique(AutomationElement parent,string name,ControlType type) {
        Condition condition=new PropertyCondition(AutomationElement.NameProperty,name);
        if(type!=null)condition=new AndCondition(condition,new PropertyCondition(AutomationElement.ControlTypeProperty,type));
        var elements=parent.FindAll(TreeScope.Descendants,condition);
        return elements.Count==1?elements[0]:null;
    }
    [MTAThread]
    static int Main(string[] args) {
        if(args.Length!=5)return 3;
        try {
            var hwnd=new IntPtr(long.Parse(args[0]));
            var target=args[4];
            if(!Regex.IsMatch(target,"^NavakBench_[a-f0-9]{32}$"))throw new Exception("Unexpected desktop.");
            IntPtr input=OpenInputDesktop(0,false,1);
            try { if(DesktopName(input,"Input")==target)throw new Exception("Target cannot be the input desktop."); }
            finally {if(input!=IntPtr.Zero)CloseDesktop(input);}
            IntPtr desktop=OpenDesktop(target,0,false,0x1ff);
            if(desktop==IntPtr.Zero||!SetThreadDesktop(desktop))throw new Exception("Cannot attach to the isolated desktop.");
            uint pid,tid=GetWindowThreadProcessId(hwnd,out pid);
            if(pid!=uint.Parse(args[1])||tid==0)throw new Exception("Window ownership changed.");
            bool enumerated=false;
            EnumDesktopWindows(desktop,delegate(IntPtr handle,IntPtr unused){if(handle==hwnd)enumerated=true;return !enumerated;},IntPtr.Zero);
            if(!enumerated)throw new Exception("Window is not on the isolated desktop.");
            bool fixture=args[2]=="fixture";
            if(!fixture && (args[2]!="app"||Environment.GetEnvironmentVariable("RUNNER_ENVIRONMENT")!="github-hosted"))throw new Exception("Disposable runner required.");
            string exe=Process.GetProcessById((int)pid).ProcessName;
            if(exe!=(fixture?"OnboardingFixture":"OpenCodexUI"))throw new Exception("Wrong owner executable.");
            var title=new StringBuilder(256);GetWindowText(hwnd,title,title.Capacity);
            if(title.ToString()!=(fixture?"Onboarding fixture":"OpenCodexUI"))throw new Exception("Wrong window title.");
            var clock=Stopwatch.StartNew();
            while(clock.ElapsedMilliseconds<15000) {
                var root=AutomationElement.FromHandle(hwnd);
                if(root!=null&&root.Current.ProcessId==(int)pid) {
                    var heading=FindUnique(root,"Welcome to OpenCodexUI",null);
                    var start=FindUnique(root,"Start",ControlType.Button);
                    object pattern;
                    if(heading!=null&&start!=null&&start.Current.IsEnabled&&start.TryGetCurrentPattern(InvokePattern.Pattern,out pattern)) {
                        ((InvokePattern)pattern).Invoke();
                        File.WriteAllText(args[3],"Invoked unique Start in the validated welcome window.");
                        return 0;
                    }
                }
                Thread.Sleep(150);
            }
            throw new Exception("No unique enabled Start was exposed by the welcome window.");
        } catch(Exception e) {File.WriteAllText(args[3],e.Message);return 1;}
    }
}
