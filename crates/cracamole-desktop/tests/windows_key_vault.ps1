param([string]$Binary, [int]$Port)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class VaultGui {
    public delegate bool Callback(IntPtr h, IntPtr p);
    [DllImport("user32.dll")] public static extern bool EnumWindows(Callback c, IntPtr p);
    [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr h, Callback c, IntPtr p);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, string s);
    [DllImport("user32.dll", EntryPoint="SendMessageW")] public static extern IntPtr SendMessageInt(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    public static string Text(IntPtr h) { var s = new StringBuilder(4096); GetWindowText(h,s,s.Capacity); return s.ToString(); }
    public static string Class(IntPtr h) { var s = new StringBuilder(256); GetClassName(h,s,s.Capacity); return s.ToString(); }
    public static IntPtr Find(uint pid) { IntPtr result = IntPtr.Zero; EnumWindows((h,p) => { uint owner; GetWindowThreadProcessId(h,out owner); if (owner == pid && Text(h).StartsWith("cracamole — Windows")) { result=h; return false; } return true; },IntPtr.Zero); return result; }
    public static IntPtr[] Children(IntPtr h) { var result = new List<IntPtr>(); EnumChildWindows(h,(child,p) => { result.Add(child); return true; },IntPtr.Zero); return result.ToArray(); }
}
'@
function Wait-For([scriptblock]$Condition, [string]$Message) {
    $deadline = [DateTime]::UtcNow.AddSeconds(20)
    while (-not (& $Condition)) { if ([DateTime]::UtcNow -ge $deadline) { throw $Message }; Start-Sleep -Milliseconds 50 }
}
function Click([IntPtr]$h) { [void][VaultGui]::SendMessage($h, 0x00F5, [IntPtr]::Zero, $null) }
function Set-Text([IntPtr]$h, [string]$s) { [void][VaultGui]::SendMessage($h, 0x000C, [IntPtr]::Zero, $s) }
function Button([string]$label) { $found = @($children | Where-Object { [VaultGui]::Text($_) -eq $label }); if ($found.Count -ne 1) { throw "找不到按鈕：$label" }; return $found[0] }
function Shown([string]$text) { @($children | Where-Object { [VaultGui]::Text($_) -eq $text }).Count -ge 1 }
function Item-Count { [VaultGui]::SendMessageInt($list, 0x018B, [IntPtr]::Zero, [IntPtr]::Zero).ToInt64() }
$env:CRACAMOLE_ADMIN_USERNAME = 'test-admin'
$env:CRACAMOLE_ADMIN_PASSWORD = 'desktop-test-password-123'
$env:CRACAMOLE_DESKTOP_SESSION_MAX_SECS = '60'
$testDir = Join-Path ([IO.Path]::GetTempPath()) ('cracamole-vault-gui-' + [Guid]::NewGuid().ToString('N'))
$env:CRACAMOLE_DESKTOP_DATA_DIR = $testDir
$process = $null
try {
    $process = Start-Process -FilePath $Binary -WindowStyle Hidden -PassThru
    Wait-For { [VaultGui]::Find([uint32]$process.Id) -ne [IntPtr]::Zero } '找不到桌面視窗'
    $window = [VaultGui]::Find([uint32]$process.Id)
    if (-not $process.WaitForInputIdle(10000)) { throw '控制項初始化逾時' }
    Wait-For {
        $script:children = [VaultGui]::Children($window)
        @($script:children | Where-Object { [VaultGui]::Class($_) -eq 'Edit' }).Count -eq 17 -and @($script:children | Where-Object { [VaultGui]::Text($_) -eq '核對身分' }).Count -eq 1
    } '找不到預期的控制項'
    $children = $script:children
    $inputs = @($children | Where-Object { [VaultGui]::Class($_) -eq 'Edit' })
    $list = @($children | Where-Object { [VaultGui]::Class($_) -eq 'ListBox' })[0]
    # 第一次登入建立私有目錄；登出後放入連線，再次登入時載入。
    Set-Text $inputs[1] $env:CRACAMOLE_ADMIN_PASSWORD
    Click (Button '登入')
    Wait-For { [IO.Directory]::Exists($testDir) -and (Shown '登出') -and (Item-Count) -eq 0 } '首次登入未完成'
    Start-Sleep -Milliseconds 500
    Click (Button '登出')
    Wait-For { Shown '已登出，請重新登入。' } '登出未完成'
    $id = '11111111-1111-4111-8111-111111111111'
    $keyId = '0f8fad5b-d9cb-469f-a165-70867728950e'
    $json = '{"' + $id + '":{"id":"' + $id + '","name":"vault","protocol":"ssh","params":{"hostname":"127.0.0.1","port":"' + $Port + '","username":"fixture","key-id":"' + $keyId + '"}}}'
    $file = Join-Path $testDir 'connections.json'
    [IO.File]::WriteAllText($file, $json)
    Set-Text $inputs[1] $env:CRACAMOLE_ADMIN_PASSWORD
    Click (Button '登入')
    Wait-For { (Item-Count) -eq 1 } '含金鑰庫引用的連線未載入'
    [void][VaultGui]::SendMessageInt($list, 0x0186, [IntPtr]::Zero, [IntPtr]::Zero)
    $refused = '此連線使用金鑰庫，桌面版尚未支援，請改用網頁版連線。'
    Click (Button '連線')
    Wait-For { Shown $refused } '連線未顯示不支援提示'
    # 複製後免保存連線同樣拒絕，且不探測主機。
    Click (Button '重新載入')
    Wait-For { -not (Shown $refused) } '提示未清除'
    [void][VaultGui]::SendMessageInt($list, 0x0186, [IntPtr]::Zero, [IntPtr]::Zero)
    Click (Button '複製')
    $once = Button '免保存連線'
    Click $once
    Wait-For { Shown $refused } '免保存連線未顯示不支援提示'
    if ([IO.File]::ReadAllText($file) -ne $json) { throw '已存連線被改寫' }
    [void][VaultGui]::PostMessage($window, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
    if (-not $process.WaitForExit(10000)) { throw '桌面程式未結束' }
} finally {
    if ($process -and -not $process.HasExited) { Stop-Process -Id $process.Id -Force; [void]$process.WaitForExit(10000) }
    if ([IO.Directory]::Exists($testDir)) { Remove-Item -LiteralPath $testDir -Recurse -Force }
}
