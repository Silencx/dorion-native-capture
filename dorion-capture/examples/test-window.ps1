# A harmless window to capture during development: redraws a counter and a moving bar ~60x/s.
# Run: powershell -NoProfile -ExecutionPolicy Bypass -File test-window.ps1 [seconds] [-Tone]
# -Tone also plays a soft 440 Hz tone in a loop, to test stream audio.
param([int]$Seconds = 60, [switch]$Tone)
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
if ($Tone) {
    # One second of a quiet sine wave as a 16-bit mono WAV, looped.
    $rate = 48000; $ms = New-Object System.IO.MemoryStream; $w = New-Object System.IO.BinaryWriter($ms)
    $w.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $w.Write([int](36 + $rate * 2)); $w.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt '))
    $w.Write([int]16); $w.Write([int16]1); $w.Write([int16]1); $w.Write([int]$rate); $w.Write([int]($rate * 2)); $w.Write([int16]2); $w.Write([int16]16)
    $w.Write([Text.Encoding]::ASCII.GetBytes('data')); $w.Write([int]($rate * 2))
    for ($i = 0; $i -lt $rate; $i++) { $w.Write([int16](600 * [math]::Sin(2 * [math]::PI * 440 * $i / $rate))) }
    $ms.Position = 0; $player = New-Object System.Media.SoundPlayer($ms); $player.PlayLooping()
}
$form = New-Object System.Windows.Forms.Form
$form.Text = 'Capture Test Window'
$form.ClientSize = New-Object System.Drawing.Size(1280, 720)
$form.StartPosition = 'CenterScreen'
$prop = [System.Windows.Forms.Control].GetProperty('DoubleBuffered', [Reflection.BindingFlags]'NonPublic,Instance')
$prop.SetValue($form, $true, $null)
$script:n = 0
$font = New-Object System.Drawing.Font('Segoe UI', 96, [System.Drawing.FontStyle]::Bold)
$form.Add_Paint({
    param($s, $e)
    $g = $e.Graphics
    $hue = ($script:n * 3) % 360
    $g.Clear([System.Drawing.Color]::FromArgb(255, [int](127 + 127 * [math]::Sin($hue * 0.0174)), 60, [int](127 + 127 * [math]::Cos($hue * 0.0174))))
    $g.FillRectangle([System.Drawing.Brushes]::White, ($script:n * 8) % 1280, 600, 80, 80)
    $g.DrawString("$($script:n)", $font, [System.Drawing.Brushes]::White, 60, 200)
})
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 15
$start = Get-Date
$timer.Add_Tick({ $script:n++; $form.Invalidate(); if (((Get-Date) - $start).TotalSeconds -gt $Seconds) { $form.Close() } })
$timer.Start()
[void]$form.ShowDialog()
