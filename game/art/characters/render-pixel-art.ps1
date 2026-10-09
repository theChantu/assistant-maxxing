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

foreach ($name in "goon_king_a", "goon_king_charge_a", "goon_king_volley_a", "goon_king_recover_a", "goon_king_phase_two_a") {
    $source = Join-Path $artRoot "$name.svg"
    $destination = Join-Path $outputRoot "$name.png"
    & $magick.Source -background none $source -filter point -resize "32x32!" -strip `
        +set date:create +set date:modify "PNG32:$destination"
    if ($LASTEXITCODE -ne 0) {
        throw "ImageMagick failed while rendering $source"
    }
}

$dinkTankSource = Join-Path $artRoot "dink_tank_a.svg"
$dinkTankDestination = Join-Path $outputRoot "dink_tank_a.png"
& $magick.Source -background none $dinkTankSource -filter point -resize "32x32!" -strip `
    +set date:create +set date:modify "PNG32:$dinkTankDestination"
if ($LASTEXITCODE -ne 0) {
    throw "ImageMagick failed while rendering $dinkTankSource"
}
