param([string]$IconFile)
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Drawing
$icon=[Drawing.Icon]::new($IconFile,256,256)
$source=$icon.ToBitmap()
try {
    foreach ($dim in @(@(202,386,126),@(269,515,168),@(336,643,210),@(403,772,252),@(430,824,268),@(164,164,134))) {
        $w,$h,$size=$dim
        $small=$w -eq $h
        $picture=[Drawing.Bitmap]::new($w,$h)
        $g=[Drawing.Graphics]::FromImage($picture)
        try {
            $g.Clear($(if($small){[Drawing.Color]::White}else{[Drawing.Color]::FromArgb(15,34,56)}))
            $g.InterpolationMode=[Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $g.PixelOffsetMode=[Drawing.Drawing2D.PixelOffsetMode]::HighQuality
            $g.DrawImage($source,[Drawing.Rectangle]::new(($w-$size)/2,($h-$size)/2,$size,$size))
            $picture.Save((Join-Path (Split-Path $IconFile) "wizard-$w.png"),[Drawing.Imaging.ImageFormat]::Png)
        } finally {
            $g.Dispose()
            $picture.Dispose()
        }
    }
} finally {
    $source.Dispose()
    $icon.Dispose()
}
