pub const SCREENZ_DOWNLOAD_URL: &str =
    "https://github.com/ScottN-PV/screenz-releases/releases/latest";

pub struct ViewerHtml<'a> {
    pub image_filename: &'a str,
    pub og_image_url: &'a str,
    pub width: u32,
    pub height: u32,
    pub show_footer: bool,
}

pub fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

pub fn render_viewer_html(opts: &ViewerHtml<'_>) -> String {
    let file = escape_html(opts.image_filename);
    let og = escape_html(opts.og_image_url);
    let w = opts.width;
    let h = opts.height;
    let is_tall = h > w.saturating_mul(7) / 5;
    let initial_class = if is_tall { "fit tall" } else { "fit" };
    let footer = if opts.show_footer {
        format!(
            r#"<footer>Shared with Screenz &middot; <a href="{SCREENZ_DOWNLOAD_URL}" rel="noopener noreferrer">Get it free</a></footer>"#
        )
    } else {
        String::new()
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="referrer" content="no-referrer">
<link rel="icon" href="data:,">
<meta property="og:type" content="website">
<meta property="og:title" content="Screenshot ({w} &times; {h})">
<meta property="og:image" content="{og}">
<meta property="og:image:width" content="{w}">
<meta property="og:image:height" content="{h}">
<meta name="twitter:card" content="summary_large_image">
<meta name="twitter:image" content="{og}">
<title>Screenshot ({w} &times; {h})</title>
<style>
:root{{color-scheme:dark;--bg:#0b1726;--bar:#102236;--card:#1a3450;--ink:#f2f7ff;--dim:#9cb3cb;--blue:#24538f;}}
*{{box-sizing:border-box;}}
body{{margin:0;background:var(--bg);color:var(--ink);font:14px/1.4 "Segoe UI",system-ui,sans-serif;min-height:100vh;display:flex;flex-direction:column;}}
header{{position:sticky;top:0;z-index:2;display:flex;align-items:center;gap:8px;padding:10px 16px;background:var(--bar);border-bottom:1px solid #1f3b58;flex-wrap:wrap;}}
.meta{{color:var(--dim);margin-right:auto;font-variant-numeric:tabular-nums;}}
button,a.btn{{appearance:none;border:0;border-radius:8px;padding:7px 13px;font:600 13px/1.2 inherit;color:var(--ink);background:var(--card);text-decoration:none;cursor:pointer;}}
button.primary{{background:var(--blue);}}
button:hover,a.btn:hover{{filter:brightness(1.12);}}
#status{{color:var(--dim);font-size:12px;}}
main{{flex:1;overflow:auto;padding:16px;display:flex;justify-content:center;align-items:flex-start;}}
main.actual{{justify-content:flex-start;align-items:flex-start;}}
main.fit img{{max-width:100%;max-height:calc(100vh - 130px);width:auto;height:auto;cursor:zoom-in;}}
main.fit.tall img{{max-height:none;max-width:min(100%,1100px);width:auto;height:auto;}}
main.actual img{{width:{w}px;height:{h}px;max-width:none;max-height:none;cursor:zoom-out;image-rendering:auto;}}
img{{display:block;border-radius:6px;box-shadow:0 8px 28px rgba(0,0,0,.45);background:#000;}}
footer{{padding:10px 16px;text-align:center;color:var(--dim);font-size:12px;border-top:1px solid #1f3b58;}}
footer a{{color:#8fc2ff;text-decoration:none;}}
footer a:hover{{text-decoration:underline;}}
</style>
</head>
<body>
<header>
<span class="meta">{w} &times; {h}</span>
<span id="status" role="status" aria-live="polite"></span>
<button id="zoom" type="button">100%</button>
<button id="copy" class="primary" type="button">Copy image</button>
<a class="btn" href="{file}" download="{file}">Download</a>
</header>
<main id="stage" class="{initial_class}"><img id="shot" src="{file}" width="{w}" height="{h}" alt="Shared screenshot"></main>
{footer}
<script>
(function(){{
var s=document.getElementById("stage"),z=document.getElementById("zoom"),i=document.getElementById("shot"),c=document.getElementById("copy"),st=document.getElementById("status");
function toggle(){{var a=s.classList.toggle("actual");s.classList.toggle("fit",!a);z.textContent=a?"Fit":"100%";}}
z.addEventListener("click",toggle);
i.addEventListener("click",toggle);
c.addEventListener("click",function(){{
if(!navigator.clipboard||!window.ClipboardItem){{st.textContent="Use right-click to copy";return;}}
fetch(i.currentSrc||i.src).then(function(r){{return r.blob();}}).then(function(b){{
return navigator.clipboard.write([new ClipboardItem({{"image/png":b}})]);
}}).then(function(){{st.textContent="Image copied";}}).catch(function(){{st.textContent="Use right-click to copy";}});
}});
}})();
</script>
</body>
</html>
"#
    )
}
