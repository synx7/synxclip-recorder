// Optional asset compiler. All runtime assets are committed alongside this file.
// From the project root run npm install --prefix target/branding --ignore-scripts @resvg/resvg-js@2.6.2 opentype.js@1.3.4 pngjs@7.0.0
// Then run node assets/brand/render.cjs
const fs = require('node:fs');
const {Resvg} = require('../../target/branding/node_modules/@resvg/resvg-js');
const ot = require('../../target/branding/node_modules/opentype.js');
const {PNG} = require('../../target/branding/node_modules/pngjs');
process.chdir(__dirname);

// Embed the original transparent PNG unchanged. Coordinates are in source pixels.
const source = fs.readFileSync('synxclip.png');
const {width, height} = PNG.sync.read(source);
const image = '<image width="'+width+'" height="'+height+'" xlink:href="data:image/png;base64,'+source.toString('base64')+'"/>';
function svg(w,h,contents) {
  return '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 '+w+' '+h+'" width="'+w+'" height="'+h+'"><title>synxclip</title>'+contents+'</svg>';
}
function mark(cx,cy,span) {
  return '<g transform="translate('+cx+' '+cy+') scale('+(span/855)+') translate(-619.5 -597.5)">'+image+'</g>';
}
function render(doc,width) {
  return new Resvg(doc,{fitTo:{mode:'width',value:width}}).render().asPng();
}
// Average supersampled pixels with alpha weighting so thin highlights survive
// at small sizes. Rune and the DIB writer both take straight RGBA.
function raster(doc,width,factor) {
  const src = PNG.sync.read(render(doc,width*factor));
  const result = new PNG({width,height:src.height/factor});
  for(let y=0;y<result.height;y++) for(let x=0;x<width;x++) {
    let a=0,r=0,g=0,b=0;
    for(let v=0;v<factor;v++) for(let u=0;u<factor;u++) {
      const i=((y*factor+v)*src.width+x*factor+u)*4;
      const weight=src.data[i+3];
      a+=weight;
      r+=src.data[i]*weight;
      g+=src.data[i+1]*weight;
      b+=src.data[i+2]*weight;
    }
    const j=(y*width+x)*4;
    if(a) {
      result.data[j]=Math.round(r/a);
      result.data[j+1]=Math.round(g/a);
      result.data[j+2]=Math.round(b/a);
      result.data[j+3]=Math.round(a/(factor*factor));
    }
  }
  return result;
}
const font=ot.loadSync('../ArchivoExpanded.ttf');
// The chrome S is the first letter of synxclip.
const word=font.getPath('ynxclip',31,19.5,20.5,{kerning:true,tracking:-22});
const lockup=svg(112,28,mark(14.5,14,29)+'<path fill="white" stroke="white" stroke-width=".34" stroke-linejoin="round" d="'+word.toPathData(3)+'"/>');
const icon=svg(1024,1024,mark(512,512,1000));
fs.writeFileSync('synxclip-lockup.svg',lockup);
fs.writeFileSync('synxclip-icon.svg',icon);
fs.writeFileSync('synxclip-lockup.png',render(lockup,1792));
fs.writeFileSync('synxclip-icon.png',render(icon,1024));
fs.writeFileSync('title.rgba',raster(lockup,224,8).data);
fs.writeFileSync('tray.rgba',raster(icon,32,32).data);
// A 7px red dot with a dark rim at the standard 16px Windows tray size.
const recording = svg(1024,1024,mark(512,512,1000)+
  '<circle cx="752" cy="752" r="254" fill="#151519"/><circle cx="752" cy="752" r="218" fill="#ff283b"/>');
fs.writeFileSync('tray-recording.rgba',raster(recording,32,32).data);
// Pack traditional 32-bit DIBs for LoadImageW and a PNG at 256 for Explorer.
const sizes=[16,20,24,28,32,40,48,64,96,128,256];
const header=Buffer.alloc(6+sizes.length*16);
header.writeUInt16LE(1,2);
header.writeUInt16LE(sizes.length,4);
let offset=header.length;
function dib(n,rgba) {
  const stride=Math.ceil(n/32)*4;
  const out=Buffer.alloc(40+n*n*4+stride*n);
  out.writeUInt32LE(40,0);
  out.writeUInt32LE(n,4);
  out.writeUInt32LE(n*2,8);
  out.writeUInt16LE(1,12);
  out.writeUInt16LE(32,14);
  out.writeUInt32LE(4*n*n,20);
  for(let y=0;y<n;y++) for(let x=0;x<n;x++){
    const i=((n-1-y)*n+x)*4,j=40+(y*n+x)*4;
    out[j]=rgba[i+2];out[j+1]=rgba[i+1];out[j+2]=rgba[i];out[j+3]=rgba[i+3];
    if(!rgba[i+3])out[40+n*n*4+y*stride+(x>>3)]|=128>>(x%8);
  }
  return out;
}
const entries=sizes.map((n,index)=>{
  const frame=raster(icon,n,Math.ceil(1024/n));
  const bytes=n===256?PNG.sync.write(frame):dib(n,frame.data);
  const pos=6+index*16;
  header[pos]=header[pos+1]=n%256;
  header.writeUInt16LE(1,pos+4);header.writeUInt16LE(32,pos+6);
  header.writeUInt32LE(bytes.length,pos+8);header.writeUInt32LE(offset,pos+12);
  offset+=bytes.length;
  return bytes;
});
fs.writeFileSync('synxclip.ico',Buffer.concat([header,...entries]));
