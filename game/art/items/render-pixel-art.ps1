$ErrorActionPreference = "Stop"

$magick = Get-Command magick -ErrorAction Stop
$itemRoot = $PSScriptRoot
$outputRoot = Join-Path $itemRoot "..\..\src\item_art"

$layers = @{
    "spiked_drink\glass_back.svg" = "spiked_drink_glass_back.png"
    "spiked_drink\liquid.svg" = "spiked_drink_liquid.png"
    "spiked_drink\glass_front.svg" = "spiked_drink_glass_front.png"
    "used_tampon\body.svg" = "used_tampon_body.png"
    "used_tampon\stain.svg" = "used_tampon_stain.png"
    "used_tampon\mold.svg" = "used_tampon_mold.png"
    "used_tampon\string.svg" = "used_tampon_string.png"
    "found_in_moms_drawer\body.svg" = "found_in_moms_drawer_body.png"
    "found_in_moms_drawer\residue.svg" = "found_in_moms_drawer_residue.png"
    "found_in_moms_drawer\detail.svg" = "found_in_moms_drawer_detail.png"
}

foreach ($layer in $layers.GetEnumerator()) {
    $source = Join-Path $itemRoot $layer.Key
    $destination = Join-Path $outputRoot $layer.Value
    & $magick.Source -background none $source -filter point -resize "24x32!" -strip `
        +set date:create +set date:modify "PNG32:$destination"
    if ($LASTEXITCODE -ne 0) {
        throw "ImageMagick failed while rendering $source"
    }
}
