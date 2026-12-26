param(
    [Parameter(Mandatory = $true)]
    [string]$Script,
    [int]$TimeoutSec = 60,
    [switch]$Headless,
    [switch]$SummaryOnly,
    [string]$LogDir = "U:\anti\yz\scratchpad\261226"
)

$ErrorActionPreference = "Stop"
$GodotExe = "U:\anti\yz\tools\godot\Godot_v4.3-stable_win64_console.exe"
$ProjectDir = "U:\anti\yz\projects\kazoku_keikaku\project"
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
$LogFile = Join-Path $LogDir ("godot_" + ([IO.Path]::GetFileNameWithoutExtension($Script)) + ".log")

$argList = @("--path", $ProjectDir, "--script", $Script)
if ($Headless) {
    $argList = @("--headless") + $argList
}

$pinfo = New-Object System.Diagnostics.ProcessStartInfo
$pinfo.FileName = $GodotExe
$pinfo.Arguments = ($argList -join " ")
$pinfo.RedirectStandardOutput = $true
$pinfo.RedirectStandardError = $true
$pinfo.UseShellExecute = $false
$pinfo.CreateNoWindow = $false

$proc = New-Object System.Diagnostics.Process
$proc.StartInfo = $pinfo
[void]$proc.Start()
$stdoutTask = $proc.StandardOutput.ReadToEndAsync()
$stderrTask = $proc.StandardError.ReadToEndAsync()

$exited = $proc.WaitForExit($TimeoutSec * 1000)
if (-not $exited) {
    Write-Host "[TIMEOUT] Exceeded ${TimeoutSec}s - killing process tree PID=$($proc.Id)"
    cmd /c "taskkill /F /T /PID $($proc.Id) >nul 2>&1"
    Start-Sleep -Milliseconds 300
    $out = if ($stdoutTask.IsCompleted) { $stdoutTask.Result } else { "" }
    $err = if ($stderrTask.IsCompleted) { $stderrTask.Result } else { "" }
    Set-Content -Path $LogFile -Value ($out + "`n--- STDERR ---`n" + $err) -Encoding UTF8
    Write-Host "LOG=$LogFile EXIT=124"
    exit 124
}

$out = $stdoutTask.Result
$err = $stderrTask.Result
$combined = $out + "`n--- STDERR ---`n" + $err
Set-Content -Path $LogFile -Value $combined -Encoding UTF8

$errLines = $combined -split "`r?`n" | Where-Object { $_ -match "ERROR|SCRIPT ERROR|FAILED|panic|RID|leaked" }
if ($SummaryOnly) {
    Write-Host "EXIT=$($proc.ExitCode) LOG=$LogFile ERR_LINES=$($errLines.Count)"
    if ($errLines.Count -gt 0) {
        $errLines | Select-Object -First 20 | ForEach-Object { Write-Host $_ }
    }
    ($out -split "`r?`n" | Where-Object { $_ -match "^\[VERIFY" } | Select-Object -Last 20) | ForEach-Object { Write-Host $_ }
} else {
    Write-Host $combined
}
exit $proc.ExitCode
