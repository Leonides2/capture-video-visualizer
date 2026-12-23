# Reúne en una carpeta el .exe y la parte de GStreamer que usa la app.
#   packaging\windows\bundle.ps1 -GStreamer C:\gstreamer\1.0\msvc_x86_64 -Output dist
param(
    [Parameter(Mandatory)] [string] $GStreamer,
    [Parameter(Mandatory)] [string] $Output,
    [string] $Executable = 'target\release\capture-video-visualizer.exe'
)
$ErrorActionPreference = 'Stop'

# Un plugin por grupo de elementos que crea la app; al usar uno nuevo hay que añadirlo aquí.
$plugins = @(
    'coreelements'       # capsfilter, queue
    'app'                # appsink
    'videoconvertscale'  # videoconvert
    'jpeg'               # jpegdec
    'audioconvert'
    'audioresample'
    'volume'
    'mediafoundation'    # video de las capturadoras
    'wasapi2'            # audio
    'videotestsrc'       # --test-source
    'audiotestsrc'
)

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -property installationPath
$dumpbin = Get-ChildItem "$vs\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" | Select-Object -Last 1
$runtime = Get-ChildItem "$vs\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT" -Directory | Select-Object -Last 1
if (-not $dumpbin -or -not $runtime) { throw 'Hacen falta las herramientas de C++ de Visual Studio' }

New-Item -ItemType Directory -Force "$Output\gstreamer-1.0" | Out-Null
$pending = [System.Collections.Generic.Queue[string]]::new()
Copy-Item $Executable $Output
$pending.Enqueue((Resolve-Path $Executable))
foreach ($plugin in $plugins) {
    $file = "$GStreamer\lib\gstreamer-1.0\gst$plugin.dll"
    Copy-Item $file "$Output\gstreamer-1.0"
    $pending.Enqueue($file)
}

# Cada DLL necesita otras: se siguen hasta llegar a las que ya trae Windows.
$seen = @{}
while ($pending.Count) {
    $file = $pending.Dequeue()
    $names = & $dumpbin /nologo /dependents $file |
        Select-String '^\s+(\S+\.dll)\s*$' | ForEach-Object { $_.Matches[0].Groups[1].Value }
    foreach ($name in $names) {
        if ($seen[$name]) { continue }
        $seen[$name] = $true
        $found = "$GStreamer\bin\$name", "$runtime\$name" | Where-Object { Test-Path $_ } | Select-Object -First 1
        if ($found) {
            Copy-Item $found $Output
            $pending.Enqueue($found)
        } elseif ($name -notmatch '^(api|ext)-ms-' -and -not (Test-Path "$env:SystemRoot\System32\$name")) {
            throw "$file necesita $name y no se encontró"
        }
    }
}

# GStreamer y sus bibliotecas exigen acompañarlas de su licencia.
$licenses = "$GStreamer\share\licenses"
if (-not (Test-Path $licenses)) { throw "No se encontraron las licencias en $licenses" }
Copy-Item $licenses "$Output\licenses" -Recurse

$size = (Get-ChildItem $Output -Recurse -File | Measure-Object Length -Sum).Sum / 1MB
'{0} DLL, {1:N0} MB' -f (Get-ChildItem $Output -Recurse -Filter *.dll).Count, $size
