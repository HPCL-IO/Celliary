"use strict";
const $ = id => document.getElementById(id);
const val = id => $(id).value.trim();
const show = (id, on) => { $(id).hidden = !on; };
const set = (id, value) => { $(id).value = value ?? ""; };
const token = location.hash.slice(1);
history.replaceState(null, "", location.pathname);
const pages = {hosts:"SSH access",prepare:"Host preparation",network:"Network & access",files:"Files & keys",review:"Review & install",launch:"Private tunnel"};
const empty = i => ({server:"node-"+(i+1),site:"site-"+(i%3+1),roles:i<2?["voter","worker","entry"]:i===2?["voter","worker"]:["worker"],address:"",user:"root",method:"operator",key:"",password:"",pin:"",privateIp:"10.74.19."+(i+1)});
let rows = [empty(0),empty(1),empty(2)], joining=empty(3), manual=empty(0);
let mode="install", page="hosts", index=0, busy=false, inspected=false, checked=false;
let connected=false, panelWindow=null, members=null;
const membership=()=> (members||rows).filter(h=>h.address).map(({server,address,pin})=>({server,address,pin}));
window.addEventListener("message",event=>{
  if(!connected || busy || !panelWindow || event.source!==panelWindow || event.origin!==new URL($("open").href).origin)return;
  const match=typeof event.data==="string" && /^celliary:join:([a-z][a-z0-9-]*)$/.exec(event.data);
  if(!match)return;
  set("cell",match[1]);switchMode("join");
  notice("Adding a server to "+match[1]+". Review the site and roles before checking.");
});
const list = () => mode==="join" ? [joining] : rows;
const steps = () => mode==="panel" ? ["launch"] : ["hosts","prepare","network","files","review"];
const csv = name => val(name).split(",").map(v=>v.trim()).filter(Boolean);
function node(name,text,attrs={}) {
  const e=document.createElement(name);
  if(text!==null)e.textContent=text;
  for(const [k,v] of Object.entries(attrs))e.setAttribute(k,v);
  return e;
}
function notice(text,kind="") {
  $("status").textContent=text;
  $("status").className=kind;
  show("status",!!text);
}
function fail(error) {
  notice(error.message||String(error),"bad");
  $("status").scrollIntoView({block:"nearest"});
}
function invalidate(){
  checked=false; inspected=false;
  show("confirm",false); show("tools",false);
  set("approvalApply",""); $("apply").disabled=true;
}
function lock(on){
  busy=on;
  document.body.classList.toggle("busy",on);
  for(const selector of ["header","aside","#screen","footer"])document.querySelector(selector).inert=on;
}
async function request(op,input=null,confirm=""){
  const res=await fetch("/api",{method:"POST",headers:{"Content-Type":"application/json","X-Celliary-Setup":token},
    body:JSON.stringify({op,input,confirm}),cache:"no-store",credentials:"omit",redirect:"error"});
  if(!res.ok)throw Error("This private link is invalid or has expired. Reopen Setup on the operator computer.");
  const data=await res.json();
  if(data.error)throw Error(data.error);
  return data;
}
async function task(op,input,phrase=""){
  if(busy)throw Error("Wait for the active task.");
  lock(true);notice("");
  const report=["check","apply","prepare","panel","inspect"].includes(op);
  $("log").replaceChildren();
  $("phase").textContent="Working";
  show("activity",report);
  try{
    await request(op,input,phrase);
    for(;;){
      const j=await request("status");
      if(report && $("log").children.length!==j.lines.length){
        $("log").replaceChildren(...j.lines.map(x=>node("li",x)));
        $("log").scrollTop=$("log").scrollHeight;
        $("activity").scrollIntoView({block:"nearest"});
      }
      if(!j.running){
        if(j.result?.Err)throw Error(j.result.Err);
        $("phase").textContent="Complete";
        if(!j.lines.length)show("activity",false);
        return j.result.Ok;
      }
      await new Promise(resolve=>setTimeout(resolve,350));
    }
  }catch(e){$("phase").textContent="Stopped";throw e;}
  finally{lock(false);}
}
function button(label,fn,attributes={}){
  const b=node("button",label,attributes);
  b.onclick=()=>Promise.resolve().then(fn).catch(fail);
  return b;
}
function field(container,row,key,title,options={}){
  const label=node("label",title,{class:options.wide?"wide":""});
  const box=node("span",null,{class:"file"});
  const control=node(options.values?"select":"input",null,{"aria-label":title,autocomplete:options.secret?"new-password":"off"});
  if(options.values) for(const [value,name] of options.values)control.add(new Option(name,value));
  if(options.secret)control.type="password";
  control.value=row[key]||"";
  control.placeholder=options.hint||"";
  control.oninput=()=>{
    row[key]=options.secret?control.value:control.value.trim();
    if(key==="address"){row.pin="";container.querySelector("[data-pin]").value="";}
    if(key==="server")hostTabs();
    invalidate();
  };
  if(options.values)control.onchange=()=>{row.key=row.password="";edit();};
  box.append(control);
  if(key==="pin"){
    control.dataset.pin="";
    box.append(button("Read key",async()=>{
      const result=await task("pin",row.address);
      row.pin=control.value=result.fingerprint; invalidate();
      notice("Compare this fingerprint with your provider console before you continue.");
    }));
  }
  if(key==="key")box.append(button("Browse",async()=>{
    const {path}=await task("browse","file");
    if(path){row.key=control.value=path;invalidate();}
  }));
  label.append(box);container.append(label);
}
function editor(target,row,panelOnly=false){
  const box=node("div",null,{class:"form"});
  field(box,row,"server","Server ID");
  field(box,row,"address","SSH address",{hint:"IP address or host:port"});
  field(box,row,"pin","SHA256 host fingerprint",{wide:true,hint:"Verify against the server console"});
  if(!panelOnly){
    field(box,row,"user","SSH user");
    field(box,row,"method","Initial login",{values:[["operator","Operator key"],["key","Separate SSH key"],["password","Password"],["file","Password file"]]});
    if(row.method==="password")field(box,row,"password","Initial password",{secret:true,wide:true});
    if(["file","key"].includes(row.method))field(box,row,"key",row.method==="file"?"Password file":"SSH private key",{wide:true});
    if(mode==="join" || !val("plan"))field(box,row,"privateIp","Private IPv4 address",{wide:true});
  }
  $(target).replaceChildren(box);
}
function hostTabs(){
  const tabs=$("hosttabs");tabs.replaceChildren();
  const hosts=list();
  hosts.forEach((h,i)=>tabs.append(button(h.server||"Host "+(i+1),()=>{index=i;edit();},{"aria-current":index===i})));
  if(mode==="install"){
    tabs.append(button("+ Host",()=>{rows.push(empty(rows.length));index=rows.length-1;invalidate();edit();},{class:"text"}));
    if(rows.length>1)tabs.append(button("Remove",()=>{rows.splice(index,1);index=0;invalidate();edit();},{class:"plain"}));
  }
}
function edit(){hostTabs();editor("editor",list()[index]);}
function panelMode(){
  const custom=val("voter")==="custom";
  show("manual",custom);
  if(custom)editor("manual",manual,true);
  $("ownerPath").textContent="Choose Key file in the panel. Your owner file is usually "+(val("ownerFile")||"initial/owner.json")+".";
}
function layout(){
  const table=$("locations");table.replaceChildren();
  for(const row of rows){
    const line=node("div",null,{class:"placement"});
    const label=node("label",row.server+" · Site ID");
    const input=node("input",null,{"aria-label":"Site for "+row.server});
    input.value=row.site;input.oninput=()=>{row.site=input.value.trim();};
    label.append(input);line.append(label);
    const roleBox=node("div",null,{class:"roles"});
    for(const role of ["worker","entry","voter","spare"]){
      const l=node("label",role);
      const control=node("input",null,{type:"checkbox",value:role,"aria-label":row.server+" "+role});
      control.checked=row.roles.includes(role);
      control.onchange=()=>{row.roles=[...roleBox.querySelectorAll("input:checked")].map(box=>box.value);};
      l.prepend(control);roleBox.append(l);
    }
    line.append(roleBox);table.append(line);
  }
}
function draw(){
  for(const id of Object.keys(pages))show(id,id===page);
  for(const tab of document.querySelectorAll("[data-mode]"))tab.setAttribute("aria-current",tab.dataset.mode===mode);
  const nav=$("steps");nav.replaceChildren();
  $("caption").textContent=mode==="panel"?"ADMINISTRATION":mode==="join"?"SERVER ADMISSION":"INSTALLATION";
  const join=mode==="join";
  steps().forEach((id,i)=>{
    const b=button(id==="review" && join?"Review & join":pages[id],()=>go(id),{"aria-current":id===page});
    b.prepend(node("span",i+1));nav.append(b);
  });
  show("back",steps().indexOf(page)>0);
  show("next",page!=="review" && page!=="launch");
  document.querySelector("#hosts h1").textContent=join?"Connect a new server":"Connect your servers";
  document.querySelector("#hosts p").textContent=join?"Choose an unused server ID. Verify the host key and reachability from this computer.":"Start with three distinct hosts, one per site. Verify fingerprints against the provider console.";
  document.querySelector("#review h1").textContent=join?"Review and join":"Review and install";
  $("apply").textContent=join?"Join server":"Install cell";
  show("profile",!join);show("load",!join);show("firstNet",!join);show("admission",join);show("authorize",join);show("recovery",!join);
  if(page==="hosts")edit();
  if(page==="network" && !join)layout();
  if(page==="prepare"){
    const target=$("target");target.replaceChildren();
    list().forEach((h,i)=>target.add(new Option(h.server+" · "+h.address,i)));
    target.value=String(index);resetInspection();
  }
  if(page==="launch"){
    $("voter").replaceChildren();
    rows.forEach((h,i)=>{if(h.address)$("voter").add(new Option(h.server+" · "+h.address,i));});
    $("voter").add(new Option("Enter a voter manually","custom"));
    set("panelKey",val("identity"));panelMode();
  }
  if(page==="review")summary();
  options();
}
function go(id){
  if(busy)return;
  page=id;notice("");show("activity",false);draw();window.scrollTo(0,0);
}
function switchMode(next){index=0;mode=next;invalidate();go(steps()[0]);}
function options(){
  show("extension",val("extend")==="mesh");
  $("members").textContent=membership().map(h=>h.server+" · "+h.address).join(", ")||"Load the cell inventory first.";
  show("layout",!val("plan"));
  show("portLabel",val("mesh")==="new");
  show("create",!$("resume").checked);
  $("policyHint").textContent=val("policy")==="preserve"?"Provision admin access and leave SSH settings in place.":"Verify a new key login and sudo before disabling password, keyboard-interactive and direct root access. Roll back on failed verification.";
}
function resetInspection(){
  inspected=false;show("tools",false);set("action","");set("approvalText","");
  $("facts").textContent="Inspection reads OS, CPU, memory, storage and service information.";
  set("firewallPeers",(mode==="join"?membership():list().filter((_,i)=>i!==Number(val("target")))).map(h=>h.address.split(":")[0]).filter(Boolean).join(", "));
  set("fwPort",mode==="join"?val("joinPort"):val("port"));approval();
}
function approval(){
  const h=list()[Number(val("target"))],op=val("action");
  show("storage",op==="disk");show("filter",op==="firewall");show("approval",!!op);
  if(!h || !op)return;
  const phrase=op==="disk"?"ERASE "+h.server+" "+val("serial"):op.toUpperCase()+" "+h.server;
  $("phrase").textContent=phrase;
  $("danger").textContent={
    disk:"Formatting is irreversible. Confirm an unused whole disk against its serial and the provider inventory. Setup creates ext4 and mounts it at /var/lib/celliary.",
    reboot:"This will interrupt the selected host. Confirm that you have recovery console access.",
    upgrade:"Only for a fresh Ubuntu 22.04 host. Back up first and verify console access. Inspect again for progress and reboot requirements.",
    firewall:"Install a persistent host filter for private service ports and restrict the mesh UDP port to peers. Verify the SSH port is separate. Existing provider rules still apply."
  }[op];
  $("perform").disabled=!inspected || val("approvalText")!==phrase;
}
function summary(){
  const items=list().map(h=>[h.server,h.user+"@"+h.address+" · "+(mode==="install" && val("plan")?"from plan":h.privateIp)]);
  items.push(["SSH policy",val("policy")],["RTT limit",val("latency")+" ms"],["Data volume",$("mount").checked?"Separate mount required":"Use existing storage"]);
  if(mode==="join")items.push(["Placement",val("cell")+" / "+val("site")],["Roles",payload().roles.join(", ")]);
  else items.push(["Network",val("mesh")==="new"?"WireGuard · UDP "+val("port"):"Existing"],["Topology",val("plan")||val("firstCell")+" · "+rows.map(r=>r.server+" ("+r.site+") "+r.roles.join(", ")).join(" / ")],["Recovery",val("output")]);
  if(mode==="join" && val("extend")==="mesh")items.push(["Extend WireGuard","UDP "+val("joinPort")+" · Add a persistent peer and route on "+$("members").textContent]);
  items.push(["Linux agent",val("binary")||"Missing"],["Panel",val("panel")||"API only"]);
  $("summary").replaceChildren(...items.flatMap(([a,b])=>[node("dt",a),node("dd",b)]));
  $("consequences").textContent="This will install packages, configure access and start services on the listed hosts. "+$("policyHint").textContent;
}
function payload(){
  const extension=mode==="join" && val("extend")==="mesh"?{hosts:membership(),port:Number(val("joinPort"))}:null;
  return {mode,extension,firstCell:val("firstCell"),resume:$("resume").checked,hosts:list(),identity:val("identity"),port:val("mesh")==="new"?Number(val("port")):null,
    latency:Number(val("latency")),plan:val("plan"),policy:val("policy"),mount:$("mount").checked,
    binary:val("binary"),panel:val("panel"),output:val("output"),root:mode==="install"&&!$("resume").checked?$("root").value:"",
    owner:mode==="join"?$("joinPassword").value:$("resume").checked?"":$("owner").value,admin:val("admin"),ownerFile:val("ownerFile"),
    cell:val("cell"),site:val("site"),roles:[...document.querySelectorAll("#admission .roles input:checked")].map(c=>c.value),
    peers:csv("peers"),greptime:val("greptime")};
}

function validate(){
  const p=payload();
  if(mode==="install" && !p.plan){
    const sites=new Set(rows.slice(0,3).map(r=>r.site));
    if(!p.firstCell || sites.size!==3 || sites.has("") || rows.some(r=>!sites.has(r.site)||!r.roles.length))
      throw Error("Enter a cell ID, three distinct sites and roles for every server.");
  }
  if(mode==="join" && !connected)throw Error("Open the Panel tab and connect a voter first.");
  if(!p.identity && list().some(h=>h.method==="operator"))throw Error("Select an operator SSH key or supply individual credentials.");
  if(mode==="install"&&!$("resume").checked){
    if(!p.root || !p.owner || p.root===p.owner)throw Error("Use distinct root and owner passwords, or choose Resume.");
    if(p.root!==$("root2").value || p.owner!==$("owner2").value)throw Error("The passwords do not match.");
  }
  if(!p.binary)throw Error("Select a Linux agent in Files & keys.");
  for(const h of list()){
    if(!h.pin || !h.address || !h.server)throw Error("Complete all host addresses, IDs and SSH fingerprints.");
  }
}
function hook(id,fn){$(id).onclick=()=>Promise.resolve().then(fn).catch(fail);}
function panelState(url){
  connected=!!url;show("open",connected);show("disconnect",connected);show("connected",connected);
  if(url)$("open").href=url+"?setup="+location.port;else $("open").removeAttribute("href");
}
for(const b of document.querySelectorAll("[data-mode]"))b.onclick=()=>switchMode(b.dataset.mode);
for(const b of document.querySelectorAll("[data-picker]"))b.onclick=async()=>{
  try{
    const {path}=await task("browse",b.hasAttribute("data-dir")?"dir":"file");
    if(path){set(b.dataset.picker,path);invalidate();}
  }catch(e){fail(e);}
};
$("screen").addEventListener("input",e=>{
  if(e.target.id==="approvalApply"){$("apply").disabled=!checked||val("approvalApply")!=="APPLY";return;}
  if(e.target.closest("#tools")){approval();return;}
  invalidate();options();
});
$("target").onchange=resetInspection;
$("voter").onchange=panelMode;
hook("importMembers",async()=>{
  const {path}=await task("browse","file");
  if(!path)return;
  members=(await task("inventory",path)).hosts;invalidate();options();
});
hook("profile",async()=>{
  const {path}=await task("browse","dir");
  if(!path)return;
  const profile=await task("profile",path);
  if(connected){await task("disconnect");panelState(null);}
  configure(profile);
});
hook("load",async()=>{
  const {path}=await task("browse","file");
  if(!path)return;
  const imported=await task("inventory",path);
  if(!imported.hosts.length)throw Error("The inventory has no hosts.");
  rows=imported.hosts.map((h,i)=>({...empty(i),...h,key:h.key||""}));index=0;invalidate();edit();
});
hook("next",()=>go(steps()[steps().indexOf(page)+1]));
hook("back",()=>go(steps()[steps().indexOf(page)-1]));
hook("inspect",async()=>{
  resetInspection();
  const facts=await task("inspect",{hosts:[list()[Number(val("target"))]],identity:val("identity")});
  $("facts").textContent=facts.facts;inspected=true;show("tools",true);
});
hook("perform",async()=>{
  if(!inspected || val("approvalText")!==$("phrase").textContent)return;
  const answer=await task("prepare",{hosts:[list()[Number(val("target"))]],identity:val("identity"),action:val("action"),
    disk:val("disk"),serial:val("serial"),firewallPeers:csv("firewallPeers"),port:Number(val("fwPort"))},val("approvalText"));
  resetInspection();notice(answer.message,"ok");
});
hook("check",async()=>{
  invalidate();validate();
  const result=await task("check",payload());
  checked=true;show("confirm",true);
  notice(result.message,"ok");$("confirm").scrollIntoView({block:"nearest"});
});
hook("apply",async()=>{
  if(!checked||val("approvalApply")!=="APPLY")return;
  validate();checked=false;$("apply").disabled=true;
  const response=await task("apply",payload(),"APPLY");
  invalidate();
  if(mode==="install"){
    $("resume").checked=true;
    set("ownerFile",response.recovery+"/owner.json");
    if(!val("identity"))set("identity",val("output")+"/operator_ed25519");
    if(!val("plan")){set("site",rows[0].site);set("cell",val("firstCell"));}
    for(const h of rows){h.user="celliary-admin";h.method="operator";h.password="";h.key="";}
  }else{
    members=[...membership(),{server:joining.server,address:joining.address,pin:joining.pin}];
    joining=empty(members.length);
  }
  for(const id of ["owner","owner2","root","root2","joinPassword"])set(id,"");
  notice(response.message+(response.recovery?" "+response.recovery:""),"ok");
  $("status").scrollIntoView({block:"nearest"});
});
$("open").onclick=event=>{
  event.preventDefault();
  panelWindow=window.open($("open").href,"_blank");
  if(!panelWindow)notice("Allow the local panel window or open the link in another tab.","bad");
};
hook("connect",async()=>{
  const h=val("voter")==="custom"?manual:rows[Number(val("voter"))];
  const {server,address,pin}=h;
  const result=await task("panel",{hosts:[{server,address,pin,user:"celliary-admin",method:"operator"}],identity:val("panelKey"),output:val("output")});
  panelState(result.url);notice(result.message,"ok");$("open").focus();
});
hook("disconnect",async()=>{await task("disconnect");panelState(null);notice("Tunnel closed.");});
hook("exit",async()=>{
  await request("exit");
  document.body.replaceChildren(node("main","Setup closed. You can close this tab.",{class:"wrap"}));
});
async function start(){
  if(!token)throw Error("Open the private link from the Celliary launcher on this computer.");
  const defaults=await request("defaults");
  lock(false);
  configure(defaults);
}
function configure(config){
  members=null;
  if(config.port)set("joinPort",config.port);
  for(const id of ["owner","owner2","root","root2","joinPassword"])set(id,"");
  joining=empty(3);
  for(const name of ["policy","firstCell","plan","binary","identity","port","latency","panel","ownerFile","output","cell","site"])if(config[name]!=null)set(name,config[name]);
  set("mesh",config.port===null && config.resume && config.policy?"existing":"new");
  $("mount").checked=!!config.mount;$("resume").checked=!!config.resume;
  if(config.hosts?.length)rows=config.hosts.map((h,i)=>({...empty(i),...h,key:h.key||""}));
  $("version").textContent="Celliary "+config.version;
  $("local").textContent="Local session";
  switchMode(config.resume && config.hosts?.length?"panel":"install");
}
lock(true);
start().catch(e=>{$("local").textContent="Offline";fail(e);});
