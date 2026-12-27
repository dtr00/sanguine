# Installs, updates and removes Sanguine on this computer, unseen, and checks what is left each time. For the build's computers
# only: it replaces a Sanguine that is installed.
#   scripts/tests/windows-installer.ps1 <installer.exe>
param([Parameter(Mandatory)][string]$Setup)
$app = "$env:LOCALAPPDATA\Programs\Sanguine"
$data = "$env:LOCALAPPDATA\Sanguine"
$entry = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Sanguine"
$link = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Sanguine.lnk"
$env:SANGUINE_NO_SOUND = "1"
$script:bad = 0

function Check($what, $ok) {
    if ($ok) { "ok   $what" } else { "BAD  $what"; $script:bad++ }
}
function Install {
    $process = Start-Process $Setup "/S" -PassThru
    if (-not $process.WaitForExit(60000)) { $process.Kill(); return -1 }
    $process.ExitCode
}
# It goes on in a copy of itself, Un.exe (Un_A.exe before NSIS 3.09), as Windows lets no program delete itself.
function Remove($meanwhile = {}) {
    $process = Start-Process "$app\uninstall.exe" "/S" -PassThru
    & $meanwhile
    $process.WaitForExit()
    foreach ($i in 1..240) { if (-not (Get-Process Un, Un_* -ErrorAction SilentlyContinue)) { break }; Start-Sleep -Milliseconds 250 }
}
function Whole { (Test-Path "$app\sanguine.exe") -and (Test-Path "$app\sanguine-engine.exe") -and (Test-Path "$app\fonts") -and (Test-Path "$app\uninstall.exe") }
function Alone { -not (Test-Path "$app.new") -and -not (Test-Path "$app.old") }
function Running { Get-Process sanguine, sanguine-engine -ErrorAction SilentlyContinue }

"-- a first install"
Check "it says that it worked" ((Install) -eq 0)
Check "all of it is there" ((Whole) -and (Alone))
Check "it is in the Start menu and in Installed apps" ((Test-Path $link) -and (Get-ItemProperty $entry).DisplayVersion)

"-- an update while Sanguine is open"
Start-Process $link
Start-Sleep 5
Check "the window and the engine run" ((Running).Count -eq 2)
Set-Content "$app\from-before.txt" "x"
New-Item -ItemType Directory -Force "$data\engine" | Out-Null
Set-Content "$data\engine\login.txt" "x"
Check "it says that it worked" ((Install) -eq 0)
Check "Sanguine was closed" (-not (Running))
Check "only the new version is there" ((Whole) -and (Alone) -and -not (Test-Path "$app\from-before.txt"))

Set-Content "$app\from-before.txt" "x"
foreach ($case in "another run", "a program in it that something else reads", "a font in it that something else reads", "a program that works in the folder") {
    "-- an update, kept from it by $case"
    switch -Wildcard ($case) {
        "another run" {
            $lock = [Threading.Mutex]::new($true, "Local\SanguineInstaller")
            New-Item -ItemType Directory "$app.new" | Out-Null
            Set-Content "$app.new\theirs.txt" "x"
        }
        "a program in it*" { $lock = [IO.File]::Open("$app\sanguine.exe", "Open", "Read", "Read") }
        "a font*" { $lock = [IO.File]::Open("$app\fonts\Inter-Regular.ttf", "Open", "Read", "Read") }
        default { $lock = $null; $other = Start-Process ping "-n 90 127.0.0.1" -WorkingDirectory $app -WindowStyle Hidden -PassThru }
    }
    Check "it says that it failed" ((Install) -eq 2)
    Remove
    if ($case -eq "another run") {
        Check "the other run's files are left alone" (Test-Path "$app.new\theirs.txt")
        Remove-Item -Recurse "$app.new"
    }
    Check "the version before is whole, after trying to remove it, too" ((Whole) -and (Alone) -and (Test-Path "$app\from-before.txt") -and (Test-Path $entry) -and (Test-Path $link))
    if ($lock) { $lock.Dispose() } else { $other.Kill(); $other.WaitForExit() }
}

"-- removing it, first while Spotify's player is in use"
New-Item -ItemType Directory -Force "$data\soloist\bin" | Out-Null
$lock = [IO.File]::Open("$data\soloist\bin\player.txt", "Create", "ReadWrite", "None")
Remove
Check "it can be tried again" ((Whole) -and (Alone) -and (Test-Path $entry))
$lock.Dispose()

"-- removing it while the player is still ending"
$lock = [IO.File]::Open("$data\soloist\bin\player.txt", "Create", "ReadWrite", "None")
Remove { Start-Sleep 1; $lock.Dispose() }
Check "nothing of the programs is left" (-not (Test-Path $app) -and (Alone) -and -not (Test-Path $link) -and -not (Test-Path $entry))
Check "Spotify's player is gone" (-not (Test-Path "$data\soloist\bin"))
Check "the login is kept" (Test-Path "$data\engine\login.txt")

if ($script:bad) { "$script:bad wrong"; exit 1 }
