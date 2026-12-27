# Gives finished Windows programs Sanguine's icon, name and version, which the title bar, the taskbar, the file manager and
# Task Manager show. Blood writes its own name and version, and has no setting for these or for an icon.
#   packaging/windows/label.ps1 build/sanguine.exe build/sanguine-engine.exe
param([Parameter(Mandatory, ValueFromRemainingArguments)][string[]]$Programs)
$ErrorActionPreference = "Stop"
$titles = @{ "sanguine" = "Sanguine"; "sanguine-engine" = "Sanguine engine" }
$root = Split-Path (Split-Path $PSScriptRoot)
$version = (Select-String -Path "$root\engine\Cargo.toml" -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
# Windows' own form has room for numbers alone. What people read is the whole of it.
$numbers = ($version -split "-")[0] -replace "\.", ","
$sdk = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\rc.exe" | Sort-Object FullName | Select-Object -Last 1
if (-not $sdk) { throw "rc.exe of the Windows SDK not found" }
$include = "${env:ProgramFiles(x86)}\Windows Kits\10\Include\$($sdk.Directory.Parent.Name)"
$work = Join-Path ([IO.Path]::GetTempPath()) "sanguine-label"
New-Item -ItemType Directory -Force $work | Out-Null

Add-Type @"
using System; using System.ComponentModel; using System.IO; using System.Runtime.InteropServices;
public static class Label {
    [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern IntPtr BeginUpdateResource(string file, bool empty);
    [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool UpdateResource(IntPtr to, IntPtr type, IntPtr name, ushort language, byte[] data, int size);
    [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool EndUpdateResource(IntPtr to, bool discard);
    // Copies what rc.exe compiled into the program. Every type and name here is a number.
    public static void Put(string res, string program) {
        IntPtr to = BeginUpdateResource(program, false);
        if (to == IntPtr.Zero) throw new Win32Exception();
        byte[] all = File.ReadAllBytes(res);
        for (int at = 0; at + 32 <= all.Length;) {
            int size = BitConverter.ToInt32(all, at), head = BitConverter.ToInt32(all, at + 4);
            ushort type = BitConverter.ToUInt16(all, at + 10), name = BitConverter.ToUInt16(all, at + 14), language = BitConverter.ToUInt16(all, at + 22);
            byte[] data = new byte[size];
            Array.Copy(all, at + head, data, 0, size);
            if (size > 0 && !UpdateResource(to, (IntPtr)type, (IntPtr)name, language, data, size)) throw new Win32Exception();
            at += (head + size + 3) & ~3;
        }
        if (!EndUpdateResource(to, false)) throw new Win32Exception();
    }
}
"@

foreach ($program in $Programs) {
    $name = [IO.Path]::GetFileNameWithoutExtension($program)
    if (-not $titles[$name]) { throw "$name has no title in label.ps1" }
    @"
#define NUMBERS $numbers,0
#define VERSION "$version"
#define PROGRAM "$name"
#define FILENAME "$name.exe"
#define TITLE "$($titles[$name])"
"@ | Set-Content -Encoding ascii "$work\names.h"
    & $sdk.FullName /nologo /i $work /i "$include\um" /i "$include\shared" /fo "$work\$name.res" "$PSScriptRoot\sanguine.rc"
    if ($LASTEXITCODE -ne 0) { throw "rc.exe failed for $name" }
    [Label]::Put("$work\$name.res", (Resolve-Path $program).Path)
    Write-Output "$program is $($titles[$name]) $version"
}
