# Press button $button (IDYES 6, IDNO 7) in process $target's message box, using
# window messages only, and print the box's text. Other windows are left alone.
param([uint32]$target, [int]$button)
Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.Runtime.InteropServices; using System.Text;
public static class Box {
  delegate bool Each(IntPtr h, IntPtr l);
  [DllImport("user32")] static extern bool EnumWindows(Each e, IntPtr l);
  [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
  [DllImport("user32")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32")] public static extern IntPtr GetDlgItem(IntPtr h, int id);
  [DllImport("user32")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  public static string Text(IntPtr h) { var s = new StringBuilder(4000); GetWindowText(h, s, 4000); return s.ToString(); }
  public static IntPtr Find(uint pid, int button) {
    var found = IntPtr.Zero;
    EnumWindows((h, l) => {
      uint p; GetWindowThreadProcessId(h, out p);
      var c = new StringBuilder(20); GetClassName(h, c, 20);
      if (p == pid && IsWindowVisible(h) && c.ToString() == "#32770" && GetDlgItem(h, button) != IntPtr.Zero && GetDlgItem(h, 0xFFFF) != IntPtr.Zero) found = h;
      return found == IntPtr.Zero;
    }, IntPtr.Zero);
    return found;
  }
}
'@
[Console]::OutputEncoding = [Text.Encoding]::UTF8
for ($i = 0; $i -lt 80; $i++) {
  $box = [Box]::Find($target, $button)
  if ($box -ne [IntPtr]::Zero) {
    [Box]::Text([Box]::GetDlgItem($box, 0xFFFF))
    [void][Box]::PostMessage([Box]::GetDlgItem($box, $button), 0xF5, [IntPtr]::Zero, [IntPtr]::Zero)
    exit 0
  }
  Start-Sleep -Milliseconds 100
}
throw 'no message box'
