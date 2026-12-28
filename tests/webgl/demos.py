"""Draw demos of WebGL libraries with the software and with the graphics card
and compare the pictures.

    python tests/webgl/demos.py --exe lumen.exe --out OUT [--only knot bloom]

The pages come through a server of our own, which puts a clock into them: it
stands still until everything is loaded, then every frame takes 16 ms. So both
runs show the same moment. OUT/<demo>-<soft|card>.png, the difference as
numbers: mean over all channels, and how many pixels are more than 24 off."""
import argparse
import http.server
import importlib.util
import json
import os
import pathlib
import threading
import time
import urllib.parse
import urllib.request

import numpy as np
from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("wpt_run", HERE.parent / "wpt/run.py")
wpt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(wpt)

PORT = 8731
BASE = f"http://demos.localhost:{PORT}/"
THREE = "https://threejs.org/examples/"
# Name: page, frames until the picture, what to wait for.
DEMOS = {
    "keyframes": (THREE + "webgl_animation_keyframes.html", 60),
    "shadows": (THREE + "webgl_shadowmap_viewer.html", 60),
    "transmission": (THREE + "webgl_materials_physical_transmission.html", 20),
    "bloom": (THREE + "webgl_postprocessing_unreal_bloom.html", 40),
    "instancing": (THREE + "webgl_instancing_dynamic.html", 40),
    "ocean": (THREE + "webgl_shaders_ocean.html", 40),
    "points": (THREE + "webgl_points_waves.html", 40),
    "volume": (THREE + "webgl_volume_cloud.html", 20),
    "map": ("https://maplibre.org/maplibre-gl-js/docs/assets/examples/globe-3d-model.html", 60),
    "babylon": ("local:babylon", 40),
    "pixi": ("local:pixi", 40),
    "godot": ("local:godot/p.html", 120),
    "gradient": ("local:gradient", 60),
}
CLOCK = """<script>(()=>{let t=1000,left=0,seed=7;const raf=window.requestAnimationFrame.bind(window);
performance.now=()=>t;const D=Date.now;Date.now=()=>1.7e12+t;Math.random=()=>{seed=(seed*16807)%2147483647;return seed/2147483647};
let list=new Map,id=0;window.requestAnimationFrame=cb=>{list.set(++id,cb);return id};window.cancelAnimationFrame=i=>{list.delete(i)};
raf(function tick(){raf(tick);if(window.__held)return;if(left>0){t+=16;if(!--left)window.__held=1}const now=[...list.values()];list.clear();for(const cb of now)try{cb(t)}catch(e){console.error(e)}});
window.__go=n=>{left=n};window.__real=D})()</script>"""
LOCAL = {
    "babylon": """<!doctype html><style>html,body,canvas{margin:0;width:100%;height:100%;overflow:hidden}</style>%s
<canvas id=c></canvas><script src="https://cdn.babylonjs.com/babylon.js"></script><script>
const e=new BABYLON.Engine(c,true),s=new BABYLON.Scene(e);s.clearColor=new BABYLON.Color4(.1,.12,.2,1);
const cam=new BABYLON.ArcRotateCamera('a',.8,1.1,9,BABYLON.Vector3.Zero(),s);
const l=new BABYLON.DirectionalLight('l',new BABYLON.Vector3(-1,-2,-1),s);l.position=new BABYLON.Vector3(5,9,5);new BABYLON.HemisphericLight('h',new BABYLON.Vector3(0,1,0),s).intensity=.4;
const g=BABYLON.MeshBuilder.CreateGround('g',{width:12,height:12},s),sh=new BABYLON.ShadowGenerator(1024,l);sh.usePercentageCloserFiltering=true;g.receiveShadows=true;
for(let i=0;i<9;i++){const m=[()=>BABYLON.MeshBuilder.CreateTorusKnot('k'+i,{radius:.4,tube:.13},s),()=>BABYLON.MeshBuilder.CreateBox('b'+i,{size:.9},s),()=>BABYLON.MeshBuilder.CreateSphere('s'+i,{diameter:1},s)][i%%3]();
m.position.set((i%%3-1)*2.2,1,((i/3|0)-1)*2.2);const p=new BABYLON.PBRMaterial('p'+i,s);p.albedoColor=BABYLON.Color3.FromHSV(i*40,.7,.9);p.metallic=i/9;p.roughness=.3+i/20;m.material=p;sh.addShadowCaster(m);s.onBeforeRenderObservable.add(()=>{m.rotation.y+=.02})}
const ps=new BABYLON.ParticleSystem('p',300,s);ps.particleTexture=BABYLON.RawTexture.CreateRGBATexture(new Uint8Array([255,255,255,255]),1,1,s);ps.emitter=new BABYLON.Vector3(0,2,0);ps.minSize=.03;ps.maxSize=.08;ps.start();
e.runRenderLoop(()=>s.render())</script>""",
    "pixi": """<!doctype html><style>html,body{margin:0;overflow:hidden}</style>%s
<script src="https://cdn.jsdelivr.net/npm/pixi.js@8.6.6/dist/pixi.min.js"></script><script>(async()=>{
const app=new PIXI.Application();await app.init({width:innerWidth,height:innerHeight,background:'#1a2030',preference:'webgl',antialias:true});document.body.append(app.canvas);
const star=app.renderer.generateTexture(new PIXI.Graphics().star(0,0,5,18).fill(0xffffff));const all=[];
for(let i=0;i<400;i++){const s=new PIXI.Sprite(star);s.anchor.set(.5);s.position.set(Math.random()*innerWidth,Math.random()*innerHeight);s.tint=Math.random()*0xffffff|0;s.blendMode=i%%3?'normal':'add';app.stage.addChild(s);all.push(s)}
const g=new PIXI.Graphics().roundRect(80,80,300,160,30).fill({color:0x3366ff,alpha:.7}).stroke({width:6,color:0xffffff});g.filters=[new PIXI.BlurFilter({strength:4})];app.stage.addChild(g);
const t=new PIXI.Text({text:'Lumen & Pixi',style:{fill:'#ffe066',fontSize:64}});t.position.set(420,120);app.stage.addChild(t);
app.ticker.add(k=>all.forEach((s,i)=>{s.rotation+=.01*(i%%7);s.x=(s.x+1)%%innerWidth}))})()</script>""",
    # A hero as many sites have it: noise moves the points of a plane.
    "gradient": """<!doctype html><style>html,body,canvas{margin:0;width:100%;height:100%;display:block;overflow:hidden}h1{position:fixed;left:60px;top:120px;font:700 80px sans-serif;color:#0a2540;mix-blend-mode:multiply}</style>%s
<canvas id=c></canvas><h1>Payments<br>infrastructure</h1><script>
const g=c.getContext('webgl2',{antialias:true});c.width=innerWidth;c.height=innerHeight;g.viewport(0,0,c.width,c.height);
const S=(t,s)=>{const x=g.createShader(t);g.shaderSource(x,s);g.compileShader(x);if(!g.getShaderParameter(x,g.COMPILE_STATUS))throw g.getShaderInfoLog(x);return x};
const p=g.createProgram();g.attachShader(p,S(g.VERTEX_SHADER,`#version 300 es
in vec2 a;uniform float t;out vec3 k;
vec3 mod289(vec3 x){return x-floor(x*(1./289.))*289.;}vec2 mod289(vec2 x){return x-floor(x*(1./289.))*289.;}vec3 permute(vec3 x){return mod289(((x*34.)+1.)*x);}
float snoise(vec2 v){const vec4 C=vec4(.211324865405187,.366025403784439,-.577350269189626,.024390243902439);vec2 i=floor(v+dot(v,C.yy));vec2 x0=v-i+dot(i,C.xx);vec2 i1=(x0.x>x0.y)?vec2(1.,0.):vec2(0.,1.);vec4 x12=x0.xyxy+C.xxzz;x12.xy-=i1;i=mod289(i);
vec3 p=permute(permute(i.y+vec3(0.,i1.y,1.))+i.x+vec3(0.,i1.x,1.));vec3 m=max(.5-vec3(dot(x0,x0),dot(x12.xy,x12.xy),dot(x12.zw,x12.zw)),0.);m=m*m;m=m*m;vec3 x=2.*fract(p*C.www)-1.;vec3 h=abs(x)-.5;vec3 ox=floor(x+.5);vec3 a0=x-ox;m*=1.79284291400159-.85373472095314*(a0*a0+h*h);
vec3 g;g.x=a0.x*x0.x+h.x*x0.y;g.yz=a0.yz*x12.xz+h.yz*x12.yw;return 130.*dot(m,g);}
const vec3 C[4]=vec3[4](vec3(.66,.38,1.),vec3(1.,.75,.35),vec3(.35,.8,1.),vec3(1.,.4,.6));
void main(){vec2 u=a*.5+.5;float n=snoise(u*vec2(1.4,2.3)+t*.1);k=vec3(1);for(int i=0;i<4;i++){float w=smoothstep(.1,.75,snoise(u*(1.+float(i)*.3)+float(i)*7.+t*.07)*.5+.5);k=mix(k,C[i],w);}
gl_Position=vec4(a.x,a.y*.8+.25+n*.18,n*.3,1);}`));
g.attachShader(p,S(g.FRAGMENT_SHADER,`#version 300 es
precision highp float;in vec3 k;out vec4 o;void main(){vec2 u=gl_FragCoord.xy;o=vec4(k-vec3(0,.04,.02)*sin(u.x*.01),1);}`));g.linkProgram(p);g.useProgram(p);
const N=220,v=[],q=[];for(let y=0;y<=N;y++)for(let x=0;x<=N;x++)v.push(x/N*2-1,y/N*2-1);for(let y=0;y<N;y++)for(let x=0;x<N;x++){const i=y*(N+1)+x;q.push(i,i+1,i+N+1,i+1,i+N+2,i+N+1)}
g.bindBuffer(g.ARRAY_BUFFER,g.createBuffer());g.bufferData(g.ARRAY_BUFFER,new Float32Array(v),g.STATIC_DRAW);g.enableVertexAttribArray(0);g.vertexAttribPointer(0,2,g.FLOAT,false,0,0);g.bindBuffer(g.ELEMENT_ARRAY_BUFFER,g.createBuffer());g.bufferData(g.ELEMENT_ARRAY_BUFFER,new Uint32Array(q),g.STATIC_DRAW);
g.enable(g.DEPTH_TEST);const u=g.getUniformLocation(p,'t');requestAnimationFrame(function f(t){requestAnimationFrame(f);g.uniform1f(u,t/300);g.clearColor(1,1,1,1);g.clear(g.COLOR_BUFFER_BIT|g.DEPTH_BUFFER_BIT);g.drawElements(g.TRIANGLES,q.length,g.UNSIGNED_INT,0)})</script>""",
}


def serve(folder, godot):
    cache = {}

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def do_GET(self):
            try:
                kind, body = self.find()
            except Exception as e:  # noqa: BLE001 (whatever the network says)
                self.send_error(502, str(e)[:80])
                return
            if kind.startswith("text/html"):
                at = max(body.lower().find(b"<head"), 0)
                at = body.find(b">", at) + 1 if at else 0
                body = body if b"window.__go" in body else body[:at] + CLOCK.encode() + body[at:]
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Cross-Origin-Opener-Policy", "same-origin")
            self.end_headers()
            self.wfile.write(body)

        def find(self):
            path = self.path.lstrip("/")
            if path.startswith("local/godot/"):
                file = godot / path[len("local/godot/"):].split("?")[0]
                kinds = {".html": "text/html", ".js": "text/javascript", ".wasm": "application/wasm"}
                return kinds.get(file.suffix, "application/octet-stream"), file.read_bytes()
            if path.startswith("common/"):
                return "text/html", b"<!doctype html>"
            if path.startswith("local/"):
                return "text/html; charset=utf-8", LOCAL[path[6:]].replace("%s", CLOCK, 1).replace("%%", "%").encode()
            if path not in cache:
                name = folder / "cache" / urllib.parse.quote(path, safe="")[:180]
                if not name.exists():
                    name.parent.mkdir(parents=True, exist_ok=True)
                    asked = urllib.request.Request("https://" + path.split("/", 1)[1], headers={"User-Agent": "Mozilla/5.0"})
                    with urllib.request.urlopen(asked, timeout=60) as r:
                        name.write_bytes(r.headers.get("Content-Type", "").encode() + b"\n" + r.read())
                cache[path] = name.read_bytes()
            kind, body = cache[path].split(b"\n", 1)
            return kind.decode() or "application/octet-stream", body

    server = http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()


def wait(browser, js, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        got = browser.poll(js)
        if got:
            return got
        time.sleep(0.2)
    return None


def draw(browser, name, out, seconds):
    page, frames = DEMOS[name]
    url = BASE + (page.replace("local:", "local/") if page.startswith("local:") else page.replace("https://", "https/"))
    browser.open(url)
    # Loaded: nothing new has come for a while.
    quiet = "window.__left||!window.__go?0:(()=>{const n=performance.getEntriesByType('resource').length;if(n!==window.__n||document.readyState!=='complete'){window.__n=n;window.__at=__real();return 0}return __real()-__at>4000?1:0})()"
    wait(browser, quiet, seconds)
    start = time.monotonic()
    browser.poll(f"__go({frames}),1")
    ended = wait(browser, "window.__held?1:0", seconds)
    took = time.monotonic() - start
    time.sleep(1)
    picture = browser.picture()
    Image.fromarray(picture).save(out)
    return picture, took if ended else -1


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--exe", required=True)
    p.add_argument("--out", type=pathlib.Path, required=True)
    p.add_argument("--godot", type=pathlib.Path, default=pathlib.Path("."))
    p.add_argument("--only", nargs="*")
    p.add_argument("--seconds", type=float, default=150)
    p.add_argument("--ways", nargs="*", default=["card", "soft"])
    a = p.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    serve(a.out, a.godot)
    wpt.BASE = f"http://demos.localhost:{PORT}"
    wpt.VIEW = (1000, 640)
    for name in a.only or DEMOS:
        pictures = []
        for way in a.ways:
            os.environ["LUMEN_WEBGL_HARDWARE"] = "1" if way == "card" else "0"
            browser = wpt.Lumen(a.exe, a.out)
            try:
                got, took = draw(browser, name, a.out / f"{name}-{way}.png", a.seconds)
                pictures.append(got.astype(np.int16))
                print(f"{name} {way}: {DEMOS[name][1]} frames in {took:.1f} s", flush=True)
            except Exception as e:  # noqa: BLE001
                print(f"{name} {way}: {type(e).__name__} {e}", flush=True)
            finally:
                browser.quit()
        if len(pictures) == 2:
            off = np.abs(pictures[0] - pictures[1])
            print(f"{name}: mean {off.mean():.2f}, {np.mean(off.max(2) > 24):.2%} of the pixels differ", flush=True)


if __name__ == "__main__":
    main()
