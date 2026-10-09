$ErrorActionPreference = "Stop"

$magick = Get-Command magick -ErrorAction Stop
$artRoot = $PSScriptRoot
$outputRoot = Join-Path $artRoot "..\..\src\character_art"

New-Item -ItemType Directory -Path $outputRoot -Force | Out-Null

foreach ($name in "player_a", "lunger_a", "coward_a") {
    $source = Join-Path $artRoot "$name.svg"
    $destination = Join-Path $outputRoot "$name.png"
    & $magick.Source -background none $source -filter point -resize "16x20!" -strip `
        +set date:create +set date:modify "PNG32:$destination"
    if ($LASTEXITCODE -ne 0) {
        throw "ImageMagick failed while rendering $source"
    }
}

$bossSource = Join-Path $artRoot "goon_king_a.svg"
$bossDestination = Join-Path $outputRoot "goon_king_a.png"
& $magick.Source -background none $bossSource -filter point -resize "32x32!" -strip `
    +set date:create +set date:modify "PNG32:$bossDestination"
if ($LASTEXITCODE -ne 0) {
    throw "ImageMagick failed while rendering $bossSource"
}
