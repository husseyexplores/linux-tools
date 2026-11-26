// The two pages the phone sees. Small, no external assets, one inline script and style allowed
// by a per-response nonce in the Content-Security-Policy. Every value from a file name or text
// is HTML-escaped.

use crate::share::{Kind, ShareList, ZipState};
use crate::util::{html_escape as esc, human_size, pct_encode, previewable};

pub fn csp(nonce: &str) -> String {
    format!(
        "Content-Security-Policy: default-src 'none'; img-src 'self'; style-src 'nonce-{nonce}'; \
         script-src 'nonce-{nonce}'; connect-src 'self'; form-action 'none'; frame-ancestors 'none'; base-uri 'none'\r\n"
    )
}

const STYLE: &str = r#"
:root{--bg:#f4f5f7;--card:#fff;--fg:#1b1d23;--dim:#6b7280;--line:#e2e4e8;--acc:#2f6fdf;--accfg:#fff;--err:#c43c4a;--ok:#2f8f4f}
@media (prefers-color-scheme:dark){:root{--bg:#16181d;--card:#22252c;--fg:#e8e8ea;--dim:#8b919c;--line:#33363e;--acc:#5b8def;--accfg:#fff;--err:#e0707a;--ok:#8fbf7f}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);font:16px/1.4 system-ui,-apple-system,"Segoe UI",Roboto,sans-serif;-webkit-text-size-adjust:100%}
main{max-width:560px;margin:0 auto;padding:16px 16px 40px}
h1{font-size:20px;margin:8px 0 4px}
.sub{color:var(--dim);font-size:14px;margin:0 0 16px}
.card{background:var(--card);border:1px solid var(--line);border-radius:14px;padding:14px;margin:0 0 12px}
.row{display:flex;align-items:center;gap:12px}
.grow{flex:1;min-width:0}
.name{font-weight:600;overflow-wrap:anywhere}
.size{color:var(--dim);font-size:14px}
.btn{display:inline-block;background:var(--acc);color:var(--accfg);border:0;border-radius:10px;padding:12px 18px;font:600 16px system-ui,sans-serif;text-decoration:none;text-align:center;cursor:pointer}
.btn.wide{display:block;width:100%;padding:16px;font-size:18px}
.btn.ghost{background:transparent;color:var(--acc);border:1px solid var(--line)}
.prev{display:block;max-width:100%;max-height:60vh;border-radius:10px;margin:0 auto 10px}
textarea{width:100%;min-height:120px;border:1px solid var(--line);border-radius:10px;padding:10px;font:15px/1.4 ui-monospace,monospace;background:var(--bg);color:var(--fg);resize:vertical}
.acts{display:flex;gap:8px;margin-top:8px;flex-wrap:wrap}
.err{color:var(--err)}.ok{color:var(--ok)}
ul{list-style:none;margin:0;padding:0}
li{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:10px 12px;margin:0 0 8px}
.bar{height:6px;background:var(--line);border-radius:3px;margin-top:8px;overflow:hidden}
.bar i{display:block;height:100%;width:0;background:var(--acc)}
li.done .bar i{background:var(--ok)}
li.fail .bar i{background:var(--err)}
.pick{position:relative;overflow:hidden}
.pick input{position:absolute;inset:0;opacity:0;font-size:200px;cursor:pointer}
.card p{margin:8px 0 0}
.foot{color:var(--dim);font-size:13px;text-align:center;margin-top:24px}
"#;

fn page(nonce: &str, title: &str, body: &str, script: &str) -> String {
    format!(
        "<!doctype html><html lang=en><head><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\">\
         <meta name=referrer content=no-referrer><title>{}</title><style nonce=\"{nonce}\">{STYLE}</style></head>\
         <body><main>{body}<p class=foot>qdrop · straight from your computer over the local network</p></main>\
         <script nonce=\"{nonce}\">{script}</script></body></html>",
        esc(title)
    )
}

fn looks_like_url(t: &str) -> Option<&str> {
    let t = t.trim();
    if (t.starts_with("https://") || t.starts_with("http://")) && !t.contains(char::is_whitespace) && t.len() < 4096 {
        Some(t)
    } else {
        None
    }
}

pub fn share_page(l: &ShareList, base: &str, nonce: &str) -> String {
    let mut b = String::new();
    let files = l.items.iter().filter(|i| !i.is_text()).count();
    let title = match (l.items.len(), l.items.first()) {
        (0, _) => "Nothing shared".to_string(),
        (1, Some(i)) => i.name.clone(),
        (n, _) => format!("{n} items"),
    };
    b.push_str(&format!("<h1>{}</h1>", esc(&title)));
    if l.items.is_empty() {
        b.push_str("<p class=sub>Drop a file or paste text into qdrop on the computer, then reload this page.</p>");
    } else {
        b.push_str(&format!("<p class=sub>{} from your computer</p>", if files == 0 { "Text" } else { "Shared" }));
    }
    if l.zip_wanted() {
        let zn = l.zip_name();
        let label = if files == 1 { "Download folder (.zip)" } else { "Download all (.zip)" };
        match &l.zip {
            ZipState::Ready(p) => b.push_str(&format!(
                "<div class=card><a class=\"btn wide\" href=\"{base}/zip/{}/{}\">{label}</a><p class=size>{} · {} files</p></div>",
                p.gen,
                pct_encode(&zn),
                human_size(p.total),
                p.entries.len()
            )),
            ZipState::Preparing { .. } => b.push_str(&format!(
                "<div class=card><button class=\"btn wide ghost\" id=zip disabled>Preparing zip…</button></div>"
            )),
            ZipState::Failed(e) => b.push_str(&format!("<div class=card><p class=err>Zip not available: {}</p></div>", esc(e))),
            ZipState::NotNeeded => {}
        }
    }
    for it in &l.items {
        let id = it.id;
        match &it.kind {
            Kind::File { size, .. } => {
                b.push_str("<div class=card>");
                if previewable(&it.name) && *size <= 40 << 20 {
                    b.push_str(&format!("<img class=prev src=\"{base}/v/{id}\" alt=\"\" loading=lazy>"));
                }
                b.push_str(&format!(
                    "<div class=row><div class=grow><div class=name>{}</div><div class=size>{}</div></div>\
                     <a class=btn href=\"{base}/f/{id}/{}\" download=\"{}\">Download</a></div></div>",
                    esc(&it.name),
                    human_size(*size),
                    pct_encode(&it.name),
                    esc(&it.name)
                ));
            }
            Kind::Folder { files, total, skipped, .. } => {
                b.push_str(&format!(
                    "<div class=card><div class=name>📁 {}</div><div class=size>{} files · {}{}</div>{}</div>",
                    esc(&it.name),
                    files.len(),
                    human_size(*total),
                    if *skipped > 0 { format!(" · {skipped} skipped (links, special files)") } else { String::new() },
                    if l.items.iter().filter(|i| !i.is_text()).count() > 1 {
                        "<div class=size>In the zip above</div>"
                    } else {
                        ""
                    }
                ));
            }
            Kind::Text { text } => {
                let open = looks_like_url(text)
                    .map(|u| format!("<a class=\"btn ghost\" href=\"{}\" rel=\"noreferrer noopener\" target=_blank>Open link</a>", esc(u)))
                    .unwrap_or_default();
                b.push_str(&format!(
                    "<div class=card><textarea id=t{id} readonly>{}</textarea>\
                     <div class=acts><button class=btn data-copy=t{id}>Copy</button>{open}</div></div>",
                    esc(text)
                ));
            }
        }
    }
    let script = format!(
        r#"
for(const b of document.querySelectorAll('[data-copy]'))b.onclick=async()=>{{
 const t=document.getElementById(b.dataset.copy);let ok=false;
 if(navigator.clipboard&&window.isSecureContext){{try{{await navigator.clipboard.writeText(t.value);ok=true}}catch(e){{}}}}
 if(!ok){{t.removeAttribute('readonly');t.focus();t.select();t.setSelectionRange(0,t.value.length);try{{ok=document.execCommand('copy')}}catch(e){{}}t.setAttribute('readonly','');}}
 b.textContent=ok?'Copied ✓':'Selected: long-press to copy';setTimeout(()=>b.textContent='Copy',2500)}};
const z=document.getElementById('zip');
if(z){{const tick=async()=>{{try{{const r=await fetch('{base}/s',{{cache:'no-store'}});const j=await r.json();
 if(j.zip==='ready'){{location.reload();return}} if(j.zip==='preparing')z.textContent='Preparing zip… '+j.pct+'%'; else {{z.textContent='Zip not available';return}}}}catch(e){{}}
 setTimeout(tick,800)}};tick()}}
"#
    );
    page(nonce, &title, &b, &script)
}

pub fn upload_page(base: &str, nonce: &str, max_upload: u64, host: &str) -> String {
    let body = format!(
        "<h1>Send to {}</h1><p class=sub>Files land in the computer's qdrop folder.</p>\
         <div class=card><label class=\"btn wide pick\">Choose photos or files<input id=pick type=file multiple></label>\
         <p class=size id=sum>Up to {} per file</p></div>\
         <ul id=list></ul>\
         <div class=card><textarea id=txt placeholder=\"Or type / paste text to send\"></textarea>\
         <div class=acts><button class=btn id=sendt>Send text</button><span id=tst class=size></span></div></div>",
        esc(host),
        human_size(max_upload)
    );
    // Each file gets a random upload id. If the connection breaks (Wi-Fi drops, the screen locks),
    // the page asks the computer how much it already has and sends only the rest.
    let script = UPLOAD_JS.replace("__BASE__", base);
    page(nonce, "Send to computer", &body, &script)
}

const UPLOAD_JS: &str = r#"
const base='__BASE__',pick=document.getElementById('pick'),list=document.getElementById('list'),sum=document.getElementById('sum');
const fmt=n=>n<1024?n+' B':n<1048576?(n/1024).toFixed(0)+' KB':n<1073741824?(n/1048576).toFixed(1)+' MB':(n/1073741824).toFixed(2)+' GB';
const rid=()=>Array.from(crypto.getRandomValues(new Uint8Array(16)),b=>b.toString(16).padStart(2,'0')).join('');
const GIVE_UP_MS=180000,STALL_MS=20000;
let queue=[],busy=false,sent=0,nok=0,nall=0,t0=0,wake=null;
const nap=ms=>new Promise(r=>{wake=r;setTimeout(r,ms)});
addEventListener('online',()=>wake&&wake());
document.addEventListener('visibilitychange',()=>{if(!document.hidden&&wake)wake()});
function status(){const s=(performance.now()-t0)/1000;sum.className='size';
 sum.textContent=nok+' of '+nall+' sent · '+fmt(sent)+(s>0.5?' · '+fmt(sent/s)+'/s':'')}
function row(f){const li=document.createElement('li');li.innerHTML='<div class=row><div class=grow><div class=name></div><div class=size></div></div></div><div class=bar><i></i></div>';
 li.querySelector('.name').textContent=f.name;li.querySelector('.size').textContent=fmt(f.size);list.appendChild(li);return li}
pick.onchange=async()=>{const files=[...pick.files];pick.value='';if(!files.length)return;
 const sz=files.reduce((a,f)=>a+f.size,0);
 try{const r=await fetch(base+'/space?bytes='+sz,{cache:'no-store'});const j=await r.json();
  if(!j.ok){sum.className='err';sum.textContent=j.error;return}}
 catch(e){sum.className='err';sum.textContent='Can’t reach the computer. Is qdrop still open?';return}
 for(const f of files){queue.push({f,li:row(f),id:rid(),done:0});nall++}
 run()};
async function run(){if(busy)return;busy=true;if(!t0)t0=performance.now();while(queue.length)await up(queue.shift());busy=false;status()}
function setDone(it,n){sent+=n-it.done;it.done=n;it.li.querySelector('.bar i').style.width=(it.f.size?100*n/it.f.size:100)+'%';status()}
// one PUT of the bytes from `off` on; resolves to {ok,name} | {offset} (continue there) | {fatal} | {lost}
function put(it,off){return new Promise(res=>{const x=new XMLHttpRequest(),sz=it.li.querySelector('.size');let seen=Date.now(),end=false,moving=false;
 const fin=v=>{if(end)return;end=true;clearInterval(dog);res(v)};
 const dog=setInterval(()=>{if(Date.now()-seen>STALL_MS){x.abort();fin({lost:1})}},2000);
 x.open('PUT',base+'/u/'+it.id+'?name='+encodeURIComponent(it.f.name)+'&size='+it.f.size+'&offset='+off);
 x.upload.onprogress=e=>{seen=Date.now();if(!moving&&e.loaded>0){moving=true;it.li.className='';sz.textContent=fmt(it.f.size)}setDone(it,off+e.loaded);if(off+e.loaded>=it.f.size)clearInterval(dog)};
 x.onload=()=>{let j={};try{j=JSON.parse(x.responseText)}catch(e){}
  if(x.status===201)fin({ok:1,name:j.name||it.f.name});
  else if(x.status===409&&typeof j.offset==='number')fin({offset:j.offset});
  else if(x.status===503||x.status===0)fin({lost:1});
  else fin({fatal:j.error||('Failed ('+x.status+')')})};
 x.onerror=()=>fin({lost:1});x.onabort=()=>fin({lost:1});
 x.send(it.f.slice(off))})}
async function up(it){const sz=it.li.querySelector('.size');it.li.className='';sz.textContent=fmt(it.f.size);
 let off=null,tries=0,since=Date.now();
 for(;;){
  if(off===null){try{const r=await fetch(base+'/u/'+it.id,{cache:'no-store'});const j=await r.json();
    off=j.size===it.f.size?j.offset:0}catch(e){}}
  let r={lost:1};
  if(off!==null){const before=it.done;setDone(it,off);r=await put(it,off);if(it.done>before)since=Date.now()}
  if(r.ok){it.li.className='done';setDone(it,it.f.size);nok++;sz.textContent=fmt(it.f.size)+' · saved as '+r.name;return}
  if(r.fatal){fail(it,r.fatal);return}
  if('offset' in r){off=r.offset;if(++tries<50)continue}
  else off=null;
  if(Date.now()-since>GIVE_UP_MS){fail(it,'Connection lost.');return}
  sz.textContent=fmt(it.done)+' of '+fmt(it.f.size)+' · connection lost, retrying…';
  await nap(Math.min(1000*2**Math.min(tries++,3),8000))}}
function fail(it,m){const sz=it.li.querySelector('.size');it.li.className='fail';sz.textContent=m+' ';
 const b=document.createElement('button');b.className='btn ghost';
 b.textContent=it.done>0&&it.done<it.f.size?'Resume':'Retry';
 b.onclick=()=>{b.remove();queue.push(it);run()};sz.appendChild(b)}
const txt=document.getElementById('txt'),tst=document.getElementById('tst');
document.getElementById('sendt').onclick=async()=>{const v=txt.value;if(!v.trim())return;tst.className='size';tst.textContent='Sending…';
 try{const r=await fetch(base+'/t',{method:'PUT',body:v,headers:{'Content-Type':'text/plain;charset=utf-8'}});
  if(r.status===201){tst.className='ok';tst.textContent='Sent ✓';txt.value=''}else{tst.className='err';tst.textContent='Failed ('+r.status+')'}}
 catch(e){tst.className='err';tst.textContent='Can’t reach the computer.'}};
"#;

pub fn message_page(nonce: &str, title: &str, msg: &str) -> String {
    page(nonce, title, &format!("<h1>{}</h1><p class=sub>{}</p>", esc(title), esc(msg)), "")
}
