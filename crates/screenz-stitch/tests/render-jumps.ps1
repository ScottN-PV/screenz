# Render local fixtures only. Use an isolated Edge profile under target.
$ErrorActionPreference='Stop'
$dir=[IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../../target/cards'))
[void][IO.Directory]::CreateDirectory($dir)
# 1. File list with icons and dates
$fileRows = New-Object System.Text.StringBuilder
$exts = @('pdf','docx','xlsx','png','zip','txt','rs','json','pptx','csv')
$colors = @('#c62828','#1565c0','#2e7d32','#6a1b9a','#ef6c00','#455a64','#ad1457','#00838f','#4e342e','#37474f')
$names = @('Quarterly_Report','Budget_Forecast','Design_Spec','Meeting_Notes','Invoice_Batch','Release_Checklist','Client_Proposal','System_Audit','Sprint_Backlog','Vendor_Contract','Photo_Archive','Roadmap_Draft','Backup_Manifest','Payroll_Summary','Asset_Inventory','Incident_Log')
$rng = New-Object System.Random 42
for ($i = 1; $i -le 180; $i++) {
    $e = $exts[$i % $exts.Length]
    $col = $colors[$i % $colors.Length]
    $base = $names[($i * 7 + 3) % $names.Length]
    $fname = "{0}_{1:D3}.{2}" -f $base, $i, $e
    $yr = 2024 + ($i % 3)
    $mo = 1 + (($i * 5) % 12)
    $dy = 1 + (($i * 11) % 28)
    $hr = 8 + (($i * 3) % 11)
    $mn = ($i * 17) % 60
    $dateStr = "{0}-{1:D2}-{2:D2} {3:D2}:{4:D2}" -f $yr, $mo, $dy, $hr, $mn
    $sizeKb = 12 + ($rng.Next(4800))
    $kind = $e.ToUpper() + " File"
    [void]$fileRows.AppendLine("<div class='row'><svg class='ico' viewBox='0 0 24 24'><path fill='$col' d='M6 2h8l6 6v14H6z'/><path fill='#fff' fill-opacity='.35' d='M14 2v6h6z'/><text x='12' y='18' text-anchor='middle' font-size='6' font-weight='700' fill='#fff'>$($e.ToUpper().Substring(0,[Math]::Min(3,$e.Length)))</text></svg><div class='name'>$fname</div><div class='date'>$dateStr</div><div class='type'>$kind</div><div class='size'>$sizeKb KB</div></div>")
}

$fileHtml = @"
<!doctype html><html><head><meta charset="utf-8"><style>
body{margin:0;background:#fff;font-family:'Segoe UI',sans-serif;font-size:13px;color:#1f1f1f;}
.hdr{display:flex;padding:10px 16px;border-bottom:1px solid #d0d7de;background:#f6f8fa;font-weight:600;color:#57606a;}
.row{display:flex;align-items:center;height:38px;padding:0 16px;border-bottom:1px solid #eaeef2;box-sizing:border-box;}
.row:nth-child(even){background:#fafbfc;}
.ico{width:22px;height:22px;margin-right:12px;flex:0 0 22px;}
.name{flex:1;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;}
.date{width:150px;color:#57606a;}
.type{width:100px;color:#57606a;}
.size{width:80px;text-align:right;color:#57606a;font-variant-numeric:tabular-nums;}
</style></head><body>
<div class='hdr'><div style='width:34px'></div><div class='name'>Name</div><div class='date'>Date modified</div><div class='type'>Type</div><div class='size'>Size</div></div>
$($fileRows.ToString())
</body></html>
"@
[IO.File]::WriteAllText("$dir\filelist.html", $fileHtml, [Text.Encoding]::UTF8)

# 2. Settings with changing switches
$setRows = New-Object System.Text.StringBuilder
$groups = @('Notifications','Privacy & Security','Display & Scaling','Audio & Input','Network & Sync','Storage & Cache','Accessibility','Keyboard & Shortcuts','Updates & Diagnostics','Developer Options','Account & Profiles','Backup & Recovery','Clipboard & History','Window Behavior','Startup Apps','Power & Sleep','Language & Region','Search & Indexing','Printing & Devices','Extensions')
$items = @(
    @('Enable background sync','Keep local workspace state synchronized when idle'),
    @('Show desktop alerts','Display subtle banners for completed tasks'),
    @('Use hardware acceleration','Prefer GPU compositing when available'),
    @('Automatic conflict resolution','Apply standard merge policy without prompting'),
    @('Compact density mode','Reduce vertical padding across list views'),
    @('Preserve session state','Restore open panels after restart'),
    @('Strict verification checks','Reject ambiguous alignments during capture')
)
for ($g = 0; $g -lt 24; $g++) {
    $title = $groups[$g % $groups.Length] + " (" + ($g + 1) + ")"
    [void]$setRows.AppendLine("<section class='card'><h2>$title</h2>")
    for ($j = 0; $j -lt $items.Length; $j++) {
        $lbl = $items[$j][0]
        $desc = $items[$j][1]
        $on = (($g + $j) % 3) -ne 0
        $cls = if ($on) { 'sw on' } else { 'sw' }
        [void]$setRows.AppendLine("<div class='item'><div class='meta'><div class='lbl'>$lbl</div><div class='desc'>$desc</div></div><div class='$cls'><div class='knob'></div></div></div>")
    }
    [void]$setRows.AppendLine("</section>")
}

$setHtml = @"
<!doctype html><html><head><meta charset="utf-8"><style>
body{margin:0;padding:16px 24px;background:#f3f3f3;font-family:'Segoe UI',sans-serif;color:#1a1a1a;}
.card{background:#fff;border:1px solid #e0e0e0;border-radius:8px;margin-bottom:16px;padding:14px 18px;}
h2{margin:0 0 10px 0;font-size:17px;font-weight:600;color:#111;}
.item{display:flex;align-items:center;justify-content:space-between;padding:10px 0;border-top:1px solid #efefef;}
.lbl{font-size:14px;font-weight:500;}
.desc{font-size:12px;color:#666;margin-top:2px;}
.sw{width:40px;height:20px;border-radius:10px;background:#c6c6c6;position:relative;flex:0 0 40px;}
.sw.on{background:#0067c0;}
.knob{width:14px;height:14px;border-radius:50%;background:#fff;position:absolute;top:3px;left:3px;}
.sw.on .knob{left:23px;}
</style></head><body>
$($setRows.ToString())
</body></html>
"@
[IO.File]::WriteAllText("$dir\settings.html", $setHtml, [Text.Encoding]::UTF8)

# 3. Compact settings with identical switches
$setRows = New-Object System.Text.StringBuilder
$groups = @('Notifications','Privacy & Security','Display & Scaling','Audio & Input','Network & Sync','Storage & Cache','Accessibility','Keyboard & Shortcuts','Updates & Diagnostics','Developer Options')
$items = @(
    @('Enable background sync','Keep local workspace state synchronized when idle'),
    @('Show desktop alerts','Display subtle banners for completed tasks'),
    @('Use hardware acceleration','Prefer GPU compositing when available'),
    @('Automatic conflict resolution','Apply standard merge policy without prompting'),
    @('Compact density mode','Reduce vertical padding across list views'),
    @('Preserve session state','Restore open panels after restart'),
    @('Strict verification checks','Reject ambiguous alignments during capture'),
    @('Hardware wheel calibration','Use raw input ticks to verify vertical scroll direction'),
    @('Preserve undo checkpoints','Keep prior edge rows for quick local recovery'),
    @('Show edge preview strip','Render the growing capture edge alongside the HUD')
)
for ($g = 0; $g -lt 12; $g++) {
    $title = $groups[$g % $groups.Length] + " (" + ($g + 1) + ")"
    [void]$setRows.AppendLine("<section class='card'><h2>$title</h2>")
    for ($j = 0; $j -lt $items.Length; $j++) {
        $lbl = $items[$j][0]
        $desc = $items[$j][1]
        # Equal switches across all sections
        [void]$setRows.AppendLine("<div class='item'><div class='meta'><div class='lbl'>$lbl</div><div class='desc'>$desc</div></div><div class='sw on'><div class='knob'></div></div></div>")
    }
    [void]$setRows.AppendLine("</section>")
}
$html = @"
<!doctype html><html><head><meta charset="utf-8"><style>
body{margin:0;padding:8px 16px;background:#f3f3f3;font-family:'Segoe UI',sans-serif;color:#1a1a1a;}
.card{background:#fff;border:1px solid #e0e0e0;border-radius:6px;margin-bottom:8px;padding:8px 14px;}
h2{margin:0 0 4px 0;font-size:16px;font-weight:600;color:#111;line-height:20px;}
.item{display:flex;align-items:center;justify-content:space-between;padding:4px 0;border-top:1px solid #efefef;}
.lbl{font-size:13px;font-weight:500;line-height:16px;}
.desc{font-size:12px;color:#555;line-height:15px;}
.sw{width:40px;height:20px;border-radius:10px;background:#0067c0;position:relative;flex:0 0 40px;}
.knob{width:14px;height:14px;border-radius:50%;background:#fff;position:absolute;top:3px;left:23px;}
</style></head><body>$($setRows.ToString())</body></html>
"@
[IO.File]::WriteAllText("$dir\settings_eq.html", $html, [Text.Encoding]::UTF8)

$edge = 'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'
Add-Type -AssemblyName System.Drawing
foreach ($name in 'settings','settings_eq','filelist') {
    $uri=([uri]"$dir\$name.html").AbsoluteUri
    $png="$dir\$name.png"
    $height=if($name -eq 'settings_eq'){5600}else{7200}
    & $edge --headless=new --disable-gpu --no-first-run --disable-background-networking --disable-sync --disable-extensions --user-data-dir="$dir\edge-jumps" --host-resolver-rules="MAP * ~NOTFOUND" --hide-scrollbars --window-size="800,$height" --screenshot="$png" "$uri" 2>&1 | Out-Null
    if ($LASTEXITCODE) {throw "Edge exit $LASTEXITCODE"}
    $b=[Drawing.Bitmap]::new($png)
    try {
        if ($b.Width -ne 800 -or $b.Height -ne $height) {throw 'unexpected dimensions'}
        $rect=[Drawing.Rectangle]::new(0,0,800,$height)
        $bits=$b.LockBits($rect,[Drawing.Imaging.ImageLockMode]::ReadOnly,[Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $bytes=[byte[]]::new(3200*$height)
        [Runtime.InteropServices.Marshal]::Copy($bits.Scan0,$bytes,0,$bytes.Length)
        $b.UnlockBits($bits)
        [IO.File]::WriteAllBytes("$dir\doc-$name-1.bin",$bytes)
    } finally { $b.Dispose() }
}
