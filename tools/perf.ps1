# Mood performance check. Usage:
#   powershell -ExecutionPolicy Bypass -File tools\perf.ps1 [-Seconds 30] [-Exe path\to\Mood.exe]
# Prints CPU (% of one core and of the whole machine), working set and private
# memory for Mood and Soloist over the given window. Run it once per phase and
# compare with docs/test-checklist.md targets.
param(
    [int]$Seconds = 30,
    [string]$Exe = ""
)

$names = @('Mood', 'muzik', 'soloist')

if ($Exe -ne "") {
    Get-Process -Name 'Mood', 'muzik' -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 800
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Start-Process $Exe -WorkingDirectory (Split-Path $Exe)
    do {
        Start-Sleep -Milliseconds 50
        $p = Get-Process -Name 'Mood', 'muzik' -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 }
    } while (-not $p -and $sw.Elapsed.TotalSeconds -lt 30)
    "startup_ms   : {0:N0}" -f $sw.Elapsed.TotalMilliseconds
    Start-Sleep -Seconds 10
}

$procs = Get-Process -Name $names -ErrorAction SilentlyContinue
if (-not $procs) { "no Mood/Soloist process running"; exit 1 }
$t0 = @{}
foreach ($p in $procs) { $t0[$p.Id] = $p.TotalProcessorTime.TotalMilliseconds }
$clock = [Diagnostics.Stopwatch]::StartNew()
Start-Sleep -Seconds $Seconds
$cores = [Environment]::ProcessorCount
$total = 0.0
foreach ($p in (Get-Process -Name $names -ErrorAction SilentlyContinue)) {
    if (-not $t0.ContainsKey($p.Id)) { continue }
    $used = $p.TotalProcessorTime.TotalMilliseconds - $t0[$p.Id]
    $one = 100 * $used / $clock.Elapsed.TotalMilliseconds
    $total += $one
    "{0,-8} pid={1,-6} cpu={2,5:N1}% of a core ({3,4:N2}% total)  ws={4,4} MB  private={5,4} MB  threads={6}" -f `
        $p.ProcessName, $p.Id, $one, ($one / $cores), [int]($p.WorkingSet64 / 1MB), [int]($p.PrivateMemorySize64 / 1MB), $p.Threads.Count
}
"all      cpu={0:N1}% of a core over {1}s ({2} cores)" -f $total, $Seconds, $cores
