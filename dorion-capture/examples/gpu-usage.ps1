# Measures how much of each GPU Dorion, its WebView2, the helper and the busiest other programs
# use. Only reads Windows' performance counters. Run: pwsh -File gpu-usage.ps1 [seconds]
param([int]$Seconds = 15)
$all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, Name
$names = @{}; foreach ($p in $all) { $names[[int]$p.ProcessId] = $p.Name }
# WebView2 processes that belong to Dorion (children of children included).
$mine = [Collections.Generic.HashSet[int]]::new()
foreach ($p in $all) { if ($p.Name -eq 'Dorion.exe') { [void]$mine.Add([int]$p.ProcessId) } }
do { $n = $mine.Count; foreach ($p in $all) { if ($mine.Contains([int]$p.ParentProcessId)) { [void]$mine.Add([int]$p.ProcessId) } } } while ($mine.Count -ne $n)
$sum = @{}
$samples = Get-Counter '\GPU Engine(*)\Utilization Percentage' -SampleInterval 1 -MaxSamples $Seconds -ErrorAction SilentlyContinue
foreach ($set in $samples) { foreach ($c in $set.CounterSamples) {
    if ($c.CookedValue -le 0 -or $c.InstanceName -notmatch '^pid_(\d+)_luid_(0x\w+_0x\w+)_phys_\d+_eng_\d+_engtype_(.*)$') { continue }
    $id = [int]$Matches[1]; $gpu = $Matches[2]; $engine = $Matches[3]
    $who = if ($names[$id] -eq 'dorion-capture.exe') { 'helper' } elseif ($mine.Contains($id)) { 'Dorion' } else { $names[$id] ?? "pid $id" }
    $sum["$gpu|$who|$engine"] += $c.CookedValue
} }
$sum.GetEnumerator() | ForEach-Object {
    $gpu, $who, $engine = $_.Key -split '\|'
    [pscustomobject]@{ Gpu = $gpu; Program = $who; Engine = $engine; AveragePercent = [math]::Round($_.Value / $Seconds, 2) }
} | Where-Object { $_.AveragePercent -ge 0.05 -or $_.Program -in 'Dorion', 'helper' } |
    Sort-Object Gpu, @{ e = 'AveragePercent'; Descending = $true } | Format-Table -AutoSize