(async()=>{
 const log=[]; const L=(...a)=>log.push(a.join(' '));
 const T=async(n,f)=>{try{const v=await f();L('=',n,typeof v==='object'?JSON.stringify(v):String(v))}catch(e){L('=',n,e.name,e.message)}};
 const canvas=document.createElement('canvas');canvas.width=64;canvas.height=48;canvas.getContext('2d').fillRect(0,0,64,48);
 const vt=canvas.captureStream(30).getVideoTracks()[0];
 const ac=new AudioContext(),dst=ac.createMediaStreamDestination();const at=dst.stream.getAudioTracks()[0];
 const vt2=canvas.captureStream(30).getVideoTracks()[0];
 const a=new RTCPeerConnection(), b=new RTCPeerConnection();
 const name=new Map([[vt.id,'V'],[at.id,'A']]);
 const S=new MediaStream([vt,at]);const S2=new MediaStream();
 const st=x=>x===S.id?'S':x===S2.id?'S2':'?';
 const tr=(n,pc)=>L('=',n,'transceivers',pc.getTransceivers().map(t=>[t.receiver.track.kind,t.mid,t.direction,t.currentDirection,!!t.sender.track,t.receiver.track.muted,t.receiver.track.readyState,t.stopped].join('/')).join(' '));
 for(const [n,pc] of [['a',a],['b',b]]){
  pc.onsignalingstatechange=()=>L(n,'signaling',pc.signalingState);
  pc.onnegotiationneeded=()=>L(n,'negotiationneeded');
  pc.onaddstream=e=>L(n,'addstream',st(e.stream.id),e.stream.getTracks().length);
  pc.onremovestream=e=>L(n,'removestream',st(e.stream.id));
  pc.ontrack=e=>{L(n,'track',e.track.kind,e.track.readyState,e.streams.map(s=>st(s.id)+s.getTracks().length),e.transceiver.mid,e.transceiver.direction,e.receiver.track===e.track,e.streams[0]&&e.streams[0]===pc.getRemoteStreams()[0]);
   for(const s of e.streams)if(!s.w){s.w=1;s.onaddtrack=e=>L(n,'addtrack',e.track.kind);s.onremovetrack=e=>L(n,'removetrack',e.track.kind)}
   e.track.onended=()=>L(n,'ended',e.track.kind)};
 }
 a.onicecandidate=e=>b.addIceCandidate(e.candidate).catch(()=>{});b.onicecandidate=e=>a.addIceCandidate(e.candidate).catch(()=>{});
 const nego=async(x,y)=>{await x.setLocalDescription();await y.setRemoteDescription(x.localDescription);await y.setLocalDescription();await x.setRemoteDescription(y.localDescription)};
 const settle=()=>new Promise(r=>setTimeout(r,60));
 const sv=a.addTrack(vt,S);const sa=a.addTrack(at,S);
 tr('a',a);
 await T('dup',()=>a.addTrack(vt,S)); await T('notrack',()=>a.addTrack({})); await T('kind',()=>a.addTransceiver('foo')); await T('noarg',()=>a.addTransceiver());
 await T('params',()=>{const p=sv.getParameters();return [Object.keys(p).sort(),p.encodings,p.rtcp,p.codecs,p.headerExtensions]});
 await T('setparams0',async()=>{await settle();return sv.setParameters({encodings:[{}]})});
 await T('setparams1',async()=>{const p=sv.getParameters();p.transactionId='x';return sv.setParameters(p)});
 await T('setparams2',async()=>{const p=sv.getParameters();p.encodings=[];return sv.setParameters(p)});
 await T('setparams3',async()=>{const p=sv.getParameters();p.encodings[0].maxBitrate=200000;p.encodings[0].scaleResolutionDownBy=2;await sv.setParameters(p);return sv.getParameters().encodings});
 await T('setparams4',async()=>{const p=sv.getParameters();p.encodings[0].scaleResolutionDownBy=0.5;return sv.setParameters(p)});
 await settle();
 await nego(a,b);await settle();tr('a',a);tr('b',b);
 await T('senders',()=>[a.getSenders().length,a.getReceivers().length,b.getSenders().length,sv.track===vt,sv.transport===null,sv.transport===sa.transport,b.getReceivers()[0].transport.state!=='closed',sv.rtcpTransport===undefined,sv.dtmf===null]);
 await T('replace',()=>sv.replaceTrack(vt2)); await T('replacekind',()=>sv.replaceTrack(at)); await T('replacenull',async()=>{await sv.replaceTrack(null);return sv.track});await T('replaceback',()=>sv.replaceTrack(vt));
 b.addTrack(vt2,S2);await settle();tr('b',b);await nego(b,a);await settle();tr('a',a);tr('b',b);
 a.removeTrack(sa);await settle();tr('a',a);await nego(a,b);await settle();tr('a',a);tr('b',b);
 const x=a.addTransceiver('audio',{direction:'recvonly'});await settle();await nego(a,b);await settle();tr('a',a);tr('b',b);
 await T('dirbad',()=>{x.direction='foo';return x.direction});await T('dirstopped',()=>{x.direction='stopped'});
 a.getTransceivers()[0].stop();await settle();tr('a',a);await nego(a,b);await settle();tr('a',a);tr('b',b);
 const v3=a.addTransceiver('video');await settle();await nego(a,b);await settle();tr('a',a);tr('b',b);
 await T('mlines',()=>[...a.localDescription.sdp.matchAll(/m=(\w+) (\d+)/g)].map(m=>m[1]+m[2]));
 await T('pref',()=>v3.setCodecPreferences([{mimeType:'video/foo',clockRate:90000}]));
 await T('caps',()=>[RTCRtpSender.getCapabilities('foo'),Object.keys(RTCRtpReceiver.getCapabilities('audio')).sort(),RTCRtpSender.getCapabilities('audio').codecs[0]]);
 await T('trackevent',()=>new RTCTrackEvent('track',{}));
 await T('statsnone',()=>a.getStats(vt2));
 const c=new RTCPeerConnection();const o=await c.createOffer({offerToReceiveAudio:true,offerToReceiveVideo:true});await T('legacy',()=>[...o.sdp.matchAll(/a=(recvonly|sendrecv)/g)].map(m=>m[1]));
 c.close();a.close();await T('closedadd',()=>a.addTrack(vt,S));await T('closedtr',()=>a.addTransceiver('audio'));tr('a',a);b.close();
 return log})()
