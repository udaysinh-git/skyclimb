# Synthesises speech to WAV files with the installed Windows voices. Never plays sound.
#
# Usage: powershell -File synth.ps1 <jobs.tsv>
# Each line of jobs.tsv: voice name <TAB> rate (-10..10) <TAB> output .wav path <TAB> text
# Output is 16 kHz, 16-bit, mono PCM. Files that already exist are skipped.
param([Parameter(Mandatory = $true)][string]$Jobs)

Add-Type -AssemblyName System.Speech
$fmt = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000, [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen, [System.Speech.AudioFormat.AudioChannel]::Mono)
$synth = New-Object System.Speech.Synthesis.SpeechSynthesizer
$done = 0
$skipped = 0
try {
    foreach ($line in [System.IO.File]::ReadLines($Jobs)) {
        if ($line.Trim() -eq '' -or $line.StartsWith('#')) { continue }
        $f = $line.Split("`t", 4)
        if ($f.Count -lt 4) { throw "bad line: $line" }
        if (Test-Path -LiteralPath $f[2]) { $skipped++; continue }
        $synth.SelectVoice($f[0])
        $synth.Rate = [int]$f[1]
        $tmp = $f[2] + '.part'
        $synth.SetOutputToWaveFile($tmp, $fmt)
        $synth.Speak($f[3])
        $synth.SetOutputToNull()
        Move-Item -LiteralPath $tmp -Destination $f[2] -Force
        $done++
    }
}
finally {
    $synth.SetOutputToNull()
    $synth.Dispose()
}
Write-Output "synthesised $done, skipped $skipped"
