import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {readFileSync} from 'node:fs';
import {availableParallelism} from 'node:os';
import {dirname} from 'node:path';

const [artifacts,target,...args]=process.argv.slice(2);
assert(artifacts&&target,'Usage: node scripts/run-rust-test.mjs ARTIFACTS TARGET|--workspace [TEST_ARGUMENTS...]');
const workspace=target==='--workspace';
const idleTimeout=Number(process.env.DIM_TEST_TIMEOUT_MS??600_000);
const wallTimeout=Number(process.env.DIM_TEST_WALL_TIMEOUT_MS??3_600_000);
for(const [name,value] of [['DIM_TEST_TIMEOUT_MS',idleTimeout],['DIM_TEST_WALL_TIMEOUT_MS',wallTimeout]])
  assert(Number.isSafeInteger(value)&&value>0,`${name} must be a positive integer`);
const defaultJobs=Math.max(3,Math.min(8,Math.floor(availableParallelism()/3)));
const jobs=workspace?Number(process.env.DIM_TEST_JOBS??defaultJobs):1;
assert(Number.isSafeInteger(jobs)&&jobs>0,'DIM_TEST_JOBS must be a positive integer');
/** The caller's arguments with libtest output capture off, keeping the caller's arguments and test selection as they are. */
function captureOff(args){
  const separator=args.indexOf('--');
  const options=separator<0?args:args.slice(0,separator);
  if(options.includes('--nocapture')) return args;
  return separator<0?[...options,'--nocapture']:[...options,'--nocapture',...args.slice(separator)];
}
/** libtest repeats this line for a test that keeps running; it says nothing about progress, so it never counts as output. */
const SLOW_TEST_NOTICE=/^test .* has been running for over \d+ seconds\s*$/;
const matches=readFileSync(artifacts,'utf8').split('\n').filter(Boolean).map(line=>JSON.parse(line))
  .filter(record=>record.reason==='compiler-artifact'&&record.profile.test&&record.executable&&(workspace||record.target.name===target));
if(workspace){
  assert(matches.length,'Expected compiled workspace test targets');
  const longTargets=new Set([
    'cli_flow',
    'cli_tui_flow',
    'cli_daemon_flow',
    'cli_session_flow',
    'transport_flow',
    'app_server_flow',
    'storage_flow',
    'xtask',
    'model_catalog_flow',
    'modality_flow',
    'capabilities_flow',
    'integration_flow',
  ]);
  matches.sort((a,b)=>Number(longTargets.has(b.target.name))-Number(longTargets.has(a.target.name)));
}else{
  assert.equal(matches.length,1,`Expected one compiled test target named ${target}`);
}
let status=0;
let stopping=false;
const active=new Set();
function groupHasNoLiveMembers(pgid){
  const listed=spawnSync('ps',['-A','-o','pgid=,stat='],{encoding:'utf8'});
  if(listed.status!==0||listed.stderr) return false;
  return listed.stdout.trim().split('\n').every(line=>{
    const [group,state]=line.trim().split(/\s+/);
    return /^\d+$/.test(group)&&state&&(Number(group)!==pgid||state.startsWith('Z'));
  });
}
function terminate(child){
  if(!child.pid) return;
  if(process.platform==='win32'){
    spawnSync('taskkill',['/PID',String(child.pid),'/T','/F'],{stdio:'ignore'});
  }else{
    const pids=[-child.pid];
    if(child.exitCode===null&&child.signalCode===null){
      const listed=spawnSync('ps',['-A','-o','pid=,ppid='],{encoding:'utf8'});
      if(listed.status===0){
        const processes=listed.stdout.trim().split('\n').map(line=>line.trim().split(/\s+/).map(Number));
        const descendants=[child.pid];
        for(const parent of descendants){
          for(const [pid,ppid] of processes) if(ppid===parent) descendants.push(pid);
        }
        pids.unshift(...descendants.slice(1).reverse());
      }else console.error(`[test] Cannot list descendants of ${child.pid}: ${listed.error?.message??listed.stderr}`);
    }
    for(const pid of pids){
      try{process.kill(pid,'SIGKILL');}
      catch(error){
        if(error.code==='ESRCH') continue;
        if(process.platform==='darwin'&&pid<0&&error.code==='EPERM'&&groupHasNoLiveMembers(-pid)) continue;
        throw error;
      }
    }
  }
}
/** Forwards a target's stream and reports every complete line that is not a slow-test notice as proof the target is alive. */
function forward(source,sink,alive){
  let pending='';
  const aliveLines=()=>{
    let end;
    while((end=pending.indexOf('\n'))>=0){
      const line=pending.slice(0,end).replace(/\r$/,'');
      pending=pending.slice(end+1);
      if(line&&!SLOW_TEST_NOTICE.test(line)) alive();
    }
  };
  source.setEncoding('utf8');
  source.on('data',chunk=>{
    pending+=chunk;
    aliveLines();
    sink.write(chunk);
  });
  source.on('end',()=>{
    aliveLines();
    if(pending&&!SLOW_TEST_NOTICE.test(pending)) alive();
  });
}
for(const [signal,code] of [['SIGINT',130],['SIGTERM',143]]){
  process.once(signal,()=>{
    stopping=true;
    status=code;
    for(const child of active) terminate(child);
  });
}
await Promise.all(Array.from({length:Math.min(jobs,matches.length)},async()=>{
  while(matches.length&&!stopping){
    const record=matches.shift();
    const started=performance.now();
    const label=`${record.target.name} (${dirname(record.manifest_path)})`;
    console.error(`[test] START ${label}`);
    const child=spawn(record.executable,captureOff(args),{cwd:dirname(record.manifest_path),stdio:[workspace?'ignore':'inherit','pipe','pipe'],detached:process.platform!=='win32'});
    active.add(child);
    let timedOut=false;
    let expired='';
    const idle=setTimeout(()=>{timedOut=true;expired=` after ${idleTimeout}ms without output`;terminate(child);},idleTimeout);
    const wall=setTimeout(()=>{timedOut=true;expired=` after ${wallTimeout}ms`;terminate(child);},wallTimeout);
    forward(child.stdout,process.stdout,()=>{if(!timedOut) idle.refresh();});
    forward(child.stderr,process.stderr,()=>{if(!timedOut) idle.refresh();});
    try{
      const [code,signal]=await once(child,'close');
      const result=timedOut?124:code??1;
      if(timedOut) console.error(`[test] TIMEOUT ${label}${expired}`);
      console.error(`[test] END ${label}: exit=${result}, signal=${signal??'none'}, ${(performance.now()-started).toFixed(0)}ms`);
      status ||= result;
    }catch(error){
      console.error(`[test] ERROR ${label}: ${error.message}`);
      status ||= 1;
    }finally{
      clearTimeout(idle);
      clearTimeout(wall);
      terminate(child);
      active.delete(child);
    }
  }
}));
process.exitCode=status;
