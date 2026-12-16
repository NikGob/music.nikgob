export const skyVertex = `#version 300 es
uniform mat4 eye, projection;
out vec3 dir;
void main(){
  vec2 p = vec2(gl_VertexID == 1 ? 3. : -1., gl_VertexID == 2 ? 3. : -1.);
  dir = mat3(eye) * vec3((p + projection[2].xy)/vec2(projection[0][0],projection[1][1]), -1.);
  gl_Position = vec4(p,1.,1.);
}`

export const skyFragment = `#version 300 es
precision highp float;
in vec3 dir;
uniform sampler2D field;
uniform float time, dim;
uniform vec3 tint, energy;
uniform vec3 origin;
out vec4 color;

float cloud(vec2 p){
  return texture(field,p*.032).r*.52 + texture(field,p*.08).r*.28
    + texture(field,p*.17).r*.14 + texture(field,p*.49).r*.06;
}
float line(float x) {
  float d=abs(fract(x-.5)-.5);
  float aa=max(.0001,fwidth(x));
  return (1.-smoothstep(.0,aa*1.25,d)) * min(1.,.017/aa);
}
void main(){
  vec3 d=normalize(dir);
  float a=atan(d.x,-d.z);
  float h=d.y;
  vec2 p=vec2(a,h);
  float t=time*.045;
  float n=cloud(p*vec2(2.,3.)+t*.2);
  vec3 sky=vec3(.014,.023,.075)+vec3(.025,.046,.09)*n;
  vec3 ice=vec3(.07,.84,.83), pink=mix(vec3(.64,.22,1.),tint,.48);
  float band=.21+.09*sin(4.*a+t)+.035*sin(8.*a-t)+.015*(n-.5);
  float dist=h-band;
  float ribbon=exp(-abs(dist)*9.)*(.44+.56*n);
  float silk=cloud(vec2(a*11.+h*2.,h*.55+t)+n*.08);
  float arc=exp(-abs(dist-.09)*4.5)*smoothstep(-.05,.08,dist);
  vec3 hue=mix(ice,pink,smoothstep(-.52,.38,sin(2.*a+t*.4)));
  sky+=hue*(ribbon*.51+arc*silk*silk*.84+exp(-abs(dist)*65.)*.08)
    *(.8+energy.x*.8+energy.y);
  sky+=vec3(.22,.19,.56)*exp(-abs(h-.04)*5.)*n;
  vec2 uv=vec2(a/6.2831853,h*.216);
  vec4 stars=texture(field,uv*4.);
  sky+=vec3(.74,.87,1.)*stars.g*(.44+.18*sin(time+stars.b*8.)+energy.z);
  sky+=tint*stars.a*.88;
  float edge=-.032;
  float y=min(-.001,d.y);
  vec2 floorPos=origin.xz+d.xz*(-1.45-origin.y)/y;
  float r=length(floorPos);
  float grid=line(r*1.48)+line(atan(floorPos.x,-floorPos.y)*15.278);
  float fade=exp(-.094*r);
  vec3 floorColor=vec3(.012,.02,.061)+hue*fade*(.12+grid*.19);
  floorColor+=mix(tint,vec3(.4,.42,1.),.5)*exp(-abs(a)*4.)*fade*(.37+energy.x);
  floorColor+=hue*.12*exp(-abs(h+.09)*12.);
  sky=mix(floorColor,sky,smoothstep(edge-.06,edge+.07,h));
  color=vec4(sky*(1.-dim*.9),1.);
}`

export const arcVertex = `#version 300 es
precision highp float;
uniform mat4 vp;
uniform vec4 arc;
uniform float centerY;
out vec2 uv;
void main(){
  uv=vec2(float(gl_VertexID/2)/64.,float(gl_VertexID%2));
  float theta=arc.x+(uv.x-.5)*arc.y;
  vec3 pos=vec3(sin(theta)*arc.z,centerY+(.5-uv.y)*arc.w,-cos(theta)*arc.z);
  gl_Position=vp*vec4(pos,1.);
}`

export const glassFragment = `#version 300 es
precision highp float;
in vec2 uv;
uniform vec3 energy,tint;
uniform float time,dim,aspect;
uniform bool deck,mr;
uniform sampler2D image;
out vec4 color;
void main(){
  vec2 p=(uv-.5)*vec2(aspect,1.);
  vec2 corner=max(abs(p)-vec2(.5*aspect-.065,.435),0.);
  float sd=pow(dot(corner*corner,corner*corner),.25)-.065;
  float aa=max(.0006,fwidth(sd));
  float mask=1.-smoothstep(-aa,aa,sd);
  float rim=exp(-abs(sd)*450.);
  vec3 base=mix(vec3(.039,.061,.14),vec3(.094,.125,.22),1.-uv.y);
  base+=tint*.065*exp(-length(p-vec2(.35,-.5))*3.);
  base+=vec3(.15,.43,.57)*exp(-length(p+vec2(.45,.5))*5.);
  base+=rim*mix(vec3(.18,.22,.33),vec3(.43,.88,.92),.5+.45*sin(uv.x*9.+uv.y*5.));
  float glass=(mr?.76:.88)-.05*uv.y;
  vec4 ink=texture(image,uv);
  if(deck){
    vec2 q=(uv-vec2(.5,.342))*vec2(aspect,1.);
    float a=atan(q.y,q.x);
    float d=length(q);
    float glow=exp(-max(0.,d-.21)*12.);
    float width=.23+.018*sin(a*7.+time)+energy.x*.034;
    float wave=.0;
    for(int i=0;i<4;i++){
      float k=float(i);
      float rr=width+.014*k+sin(a*11.-time*.6+k)*(.01+energy.y*.06);
      wave+=.26*exp(-abs(d-rr)*290.);
    }
    float bars=pow(.5+.5*cos(a*142.),6.)*(1.-smoothstep(.26,.34,d));
    vec3 shine=mix(tint,vec3(.26,.9,.95),.39+.32*sin(a+time*.3));
    float clearText=1.-smoothstep(.20,.25,abs(q.y));
    base+=shine*((wave+bars*energy.y)*clearText+glow*(.49+energy.x*.57))* (mr?.58:1.);
    float cover=step(.2199-abs(q.x),.0)+step(.2199-abs(q.y),.0);
    ink*=1.-dim*min(1.,cover);
    glass=mix(glass,clamp(wave+glow*.52,0.,1.),dim);
  } else glass*=1.-dim;
  if(!deck) ink*=1.-dim;
  // Canvas texture is premultiplied. XR compositor expects premultiplied output.
  color=(ink+vec4(base*glass,glass)*(1.-ink.a))*mask;
}`

export const lineFragment = `#version 300 es
precision highp float;
in vec2 uv;
uniform sampler2D image;
uniform vec3 row;
out vec4 color;
void main(){
  vec2 tc=vec2(uv.x,(row.x+uv.y)/9.);
  color=texture(image,tc,row.z)*row.y;
}`
export const beamVertex = `#version 300 es
uniform mat4 vp;
uniform vec3 start,end;
uniform float dotSize;
void main(){
  gl_Position=vp*vec4(gl_VertexID==0?start:end,1.);
  gl_PointSize=dotSize;
}`
export const beamFragment = `#version 300 es
precision highp float;
uniform float dotSize;
out vec4 color;
void main(){
  float a=dotSize>1.?1.-smoothstep(.31,.5,length(gl_PointCoord-.5)):.62;
  color=vec4(.71,.99,.97,1.)*a;
}`
