# Draws the app icon (a controller with sound waves) and writes assets/icon.png and
# assets/icon.ico + assets/icon-active.ico (PNG entries: 16, 24, 32, 48, 64, 128, 256).
# Run: powershell -ExecutionPolicy Bypass -File assets\make-icon.ps1
Add-Type -AssemblyName System.Drawing

$here = Split-Path -Parent $MyInvocation.MyCommand.Path

function New-RoundRect([single]$x, [single]$y, [single]$w, [single]$h, [single]$r) {
    $p = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = 2 * $r
    $p.AddArc($x, $y, $d, $d, 180, 90)
    $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $p.CloseFigure()
    return $p
}

function Draw-Icon([int]$size, $accent) {
    $bmp = New-Object System.Drawing.Bitmap $size, $size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $g.PixelOffsetMode = 'HighQuality'
    $g.Clear([System.Drawing.Color]::Transparent)
    $s = $size / 256.0
    $g.ScaleTransform($s, $s)

    # Background tile.
    $bg = New-RoundRect 8 8 240 240 52
    $grad = New-Object System.Drawing.Drawing2D.LinearGradientBrush (New-Object System.Drawing.PointF 0, 0), (New-Object System.Drawing.PointF 256, 256), ([System.Drawing.Color]::FromArgb(255, 0x2B, 0x3A, 0x8C)), ([System.Drawing.Color]::FromArgb(255, 0x10, 0x14, 0x24))
    $g.FillPath($grad, $bg)

    # Controller body: a bar with two drooping grips.
    $white = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(255, 0xF4, 0xF6, 0xFF))
    $body = New-Object System.Drawing.Drawing2D.GraphicsPath
    $body.FillMode = 'Winding'
    $body.AddPath((New-RoundRect 34 92 156 64 30), $false)
    $grip = New-Object System.Drawing.Drawing2D.GraphicsPath
    $grip.AddPolygon([System.Drawing.PointF[]]@(
        (New-Object System.Drawing.PointF 38, 120), (New-Object System.Drawing.PointF 82, 118),
        (New-Object System.Drawing.PointF 70, 188), (New-Object System.Drawing.PointF 44, 192)))
    $body.AddPath($grip, $false)
    $grip2 = New-Object System.Drawing.Drawing2D.GraphicsPath
    $grip2.AddPolygon([System.Drawing.PointF[]]@(
        (New-Object System.Drawing.PointF 142, 118), (New-Object System.Drawing.PointF 186, 120),
        (New-Object System.Drawing.PointF 180, 192), (New-Object System.Drawing.PointF 154, 188)))
    $body.AddPath($grip2, $false)
    $g.FillPath($white, $body)
    $g.FillEllipse($white, 38, 166, 34, 34)
    $g.FillEllipse($white, 152, 166, 34, 34)

    # D-pad and face buttons cut out in the background colour.
    $dark = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(255, 0x1C, 0x24, 0x52))
    $g.FillRectangle($dark, 56, 116, 30, 10)
    $g.FillRectangle($dark, 66, 106, 10, 30)
    foreach ($b in @(@(148, 102), @(148, 130), @(134, 116), @(162, 116))) {
        $g.FillEllipse($dark, $b[0] - 6, $b[1] - 6 + 4, 12, 12)
    }

    # Sound waves above the controller.
    foreach ($i in 0..2) {
        $r = 18 + $i * 19
        $pen = New-Object System.Drawing.Pen $accent, 10
        $pen.StartCap = 'Round'; $pen.EndCap = 'Round'
        $g.DrawArc($pen, 186 - $r, 82 - $r, 2 * $r, 2 * $r, -75, 70)
        $pen.Dispose()
    }
    $g.Dispose()
    return $bmp
}

function Write-Ico([string]$name, $accent, [string]$png) {
    $sizes = 16, 24, 32, 48, 64, 128, 256
    $pngs = @()
    foreach ($size in $sizes) {
        $bmp = Draw-Icon $size $accent
        $ms = New-Object System.IO.MemoryStream
        $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
        if ($png -and $size -eq 256) { $bmp.Save((Join-Path $here $png), [System.Drawing.Imaging.ImageFormat]::Png) }
        $bmp.Dispose()
        $pngs += , $ms.ToArray()
    }

    $out = New-Object System.IO.MemoryStream
    $w = New-Object System.IO.BinaryWriter $out
    $w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
    $offset = 6 + 16 * $sizes.Count
    for ($i = 0; $i -lt $sizes.Count; $i++) {
        $dim = if ($sizes[$i] -ge 256) { 0 } else { $sizes[$i] }
        $w.Write([byte]$dim); $w.Write([byte]$dim); $w.Write([byte]0); $w.Write([byte]0)
        $w.Write([uint16]1); $w.Write([uint16]32)
        $w.Write([uint32]$pngs[$i].Length); $w.Write([uint32]$offset)
        $offset += $pngs[$i].Length
    }
    foreach ($p in $pngs) { $w.Write($p) }
    $w.Flush()
    [System.IO.File]::WriteAllBytes((Join-Path $here $name), $out.ToArray())
    Write-Output "Wrote $name"
}

# Blue waves: the app icon. Green waves: the tray icon while streaming.
Write-Ico 'icon.ico' ([System.Drawing.Color]::FromArgb(255, 0x6E, 0xA8, 0xFF)) 'icon.png'
Write-Ico 'icon-active.ico' ([System.Drawing.Color]::FromArgb(255, 0x54, 0xD6, 0xA4)) ''
