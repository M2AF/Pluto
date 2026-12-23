# Print whether the webview inside process $target's extension popup is on
# screen. The page itself cannot tell: the test tool makes it think it is.
param([uint32]$target)
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public static class Popup {
  [DllImport("user32", CharSet = CharSet.Unicode)] static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
  [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  [DllImport("user32")] static extern bool IsWindowVisible(IntPtr h);
  public static string State(uint pid) {
    for (var h = IntPtr.Zero; (h = FindWindowEx(IntPtr.Zero, h, "PlutoPopup", null)) != IntPtr.Zero;) {
      uint p; GetWindowThreadProcessId(h, out p);
      if (p != pid) continue;
      var view = FindWindowEx(h, IntPtr.Zero, null, null);
      return view != IntPtr.Zero && IsWindowVisible(view) ? "shown" : "hidden";
    }
    return "none";
  }
}
'@
[Popup]::State($target)
