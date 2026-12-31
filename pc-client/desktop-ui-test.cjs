/* Browser-only integration test of the actual Tauri frontend entry point.
 * Isolated fixture backend: no real device, server, file or credentials.
 * The file is not imported by the production HTML.
 */
const { chromium } = require('playwright');
const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const http = require('node:http');
(async () => {
  const appRoot = path.resolve(__dirname,'src');
  const files = {'/':'index.html','/index.html':'index.html','/main.js':'main.js','/app.css':'app.css'};
  const server = http.createServer(async (req,res) => {
    const file = files[new URL(req.url,"http://127.0.0.1").pathname];
    if (!file) { res.writeHead(404);res.end();return; }
    const type = file.endsWith('.js')?'text/javascript':file.endsWith('.css')?'text/css':'text/html';
    res.writeHead(200,{'Content-Type':type+'; charset=utf-8'});
    res.end(await fs.readFile(path.join(appRoot,file)));
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const url = 'http://127.0.0.1:'+server.address().port;
  const browser = await chromium.launch({headless:true,...(process.env.CHROMIUM_PATH?{executablePath:process.env.CHROMIUM_PATH}:{})});
  try {
    const page = await browser.newPage({viewport:{width:1280,height:850},deviceScaleFactor:1});
    const errors=[];
    page.on('pageerror',error=>errors.push(error.message));
    await page.route('**/*',route=>route.request().url().startsWith(url+'/')||route.request().url().startsWith('data:')?route.continue():route.abort());
    await page.addInitScript(()=>{
      const calls=[],listeners={},files=[{relative_path:'产品路线图.pdf',size_bytes:24680,modified_at:'2026-12-30T11:00:00Z'},{relative_path:'nested/会议纪要.docx',size_bytes:1024,modified_at:'2026-12-29T10:00:00Z'}];
      let paused=false,deleted=false,serverFailed=false,listFailed=false,relayOnline=false,workerBusy=false,showConflict=false;
      let updateState={phase:'current',current_version:'0.1.1',latest_version:null,downloaded_bytes:0,total_bytes:null,message:'已是当前正式版本'}, finishUpdate;
      function emitUpdate(patch){updateState={...updateState,...patch};listeners['desktop-update-status']?.({payload:updateState});}

      const ux41 = new URLSearchParams(location.search).has("ux41");
      const longName='研发资料共享与跨设备传输测试'.repeat(5).slice(0,64);
      const longPath=longName+'.pdf';
      const pendingNode='0123456789abcdef'.repeat(4);
      const trustedNode=ux41?'fedcba9876543210'.repeat(4):'fixture-public-id';
      const conflict={relative_path:ux41?longPath:'fixture-conflict.txt',action_id:'synthetic-review-action',copy_path:ux41?longName+'-copy.pdf':'fixture-conflict-copy.txt'};
      if(ux41)files.push({relative_path:longPath,size_bytes:256,modified_at:'2026-12-30T11:00:00Z'});
      const fresh = new URLSearchParams(location.search).has("fresh");
      const readOnly = new URLSearchParams(location.search).has("readonly");
      const ux33 = new URLSearchParams(location.search).has("ux33");
      if(ux33)files.push(...[
        ['a-image.png',400,'2026-12-28T10:00:00Z'],['z-archive.zip',1000,'2026-12-27T10:00:00Z'],
        ['b-sheet.xlsx',200,'2026-12-26T10:00:00Z'],['c-audio.mp3',600,'2026-12-25T10:00:00Z'],['d-log.md',800,'2026-12-24T10:00:00Z'],
      ].map(([relative_path,size_bytes,modified_at])=>({relative_path,size_bytes,modified_at})));
      let delayList=false;
      let activeRelay=fresh?"":"https://private-relay.invalid",savedRelay=activeRelay,relayRevision=0,restartBlocked=true;
      let sharedPath=fresh?null:'D:/fixture/Documents', paired=!fresh, pickerCalls=0;
      let archiveSaved=!fresh&&!readOnly,cleanupEnabled=false,cleanupFail=false,pendingPairing=null,qrExpirySecs=120,deviceLabel=ux41?longName:'我的手机',includeArchiveFolder=false,downloadOutcome='cancel';
      const fixtureToken='synthetic-independent-device-token-not-a-real-secret';
      const quota={limit_bytes:10737418240,used_bytes:12345,warning_reached:false,is_full:false};
      const archivedVersion={id:'history-fixture-id',relative_path:ux41?longPath:'archive.pdf',size_bytes:42,saved_at:1767081600,reason:'replace'};
      let historyPurged=false,purgeNonce=null,previewSerial=0;
      const historyQuota=()=>({total_records:historyPurged?0:1,history_used_bytes:historyPurged?0:42,history_limit_bytes:10737418240});
      const data={
        desktop_window_visible:()=>true,
        desktop_update_status:()=>updateState,
        check_desktop_update:()=>{emitUpdate({phase:'available',latest_version:'0.1.2',message:'发现新版本，可下载安装并自动重启'});return updateState;},
        install_desktop_update:({expectedVersion})=>{
          if(updateState.phase!=='available'||expectedVersion!==updateState.latest_version)throw Error('version changed');
          emitUpdate({phase:'downloading',downloaded_bytes:1024,total_bytes:4096,message:'正在下载安装包…'});
          return new Promise((_,reject)=>{finishUpdate=()=>{
            emitUpdate({phase:'available',downloaded_bytes:0,total_bytes:null,message:'安装包签名或版本验证失败，未安装'});
            reject(Error('verification failed'));
          };});
        },
        get_config:()=>({shared_dir:sharedPath,server_url:archiveSaved?'https://mock.invalid':'http://127.0.0.1:8080',has_archive_token:archiveSaved,archive_configured:archiveSaved,config_read_only:readOnly,autostart_enabled:false,relay_url:savedRelay}),
        save_server_settings:()=>{if(readOnly)throw Error('locked');archiveSaved=true;},
        choose_shared_directory:()=>++pickerCalls===1?null:'D:/fixture/NewDocs',
        set_shared_directory:(args)=>{if(readOnly)throw Error('locked');sharedPath=args.path;return sharedPath;},
        list_shared_files:async()=>{if(delayList)await new Promise(resolve=>setTimeout(resolve,400));if(listFailed)throw Error('fixture list failed');return sharedPath?files:[];},
        list_server_files:()=>deleted?[]:[{relative_path:ux41?longPath:'archive.pdf',size_bytes:42,modified_at:'2026-12-30T10:00:00Z'},...(includeArchiveFolder?[{relative_path:'项目/嵌套报告.pdf',size_bytes:56,modified_at:'2026-12-30T10:00:00Z'}]:[])],
        locate_shared_file:()=>{},
        download_archive_to_local:({path})=>{if(downloadOutcome==='failure')throw Error('文件 SHA-256 完整性校验失败，未保存文件');return downloadOutcome==='cancel'?null:{path:'D:/fixture/Downloads/'+path,bytes:42};},
        fetch_server_quota:()=>{if(serverFailed)throw Error('fixture offline');return quota;},
        get_server_cleanup_settings:()=>({auto_cleanup_enabled:cleanupEnabled}),
        set_server_cleanup_settings:({autoCleanupEnabled,retentionDays})=>{if(cleanupFail)throw Error('fixture cleanup unavailable');if(retentionDays!==3)throw Error('wrong days');cleanupEnabled=autoCleanupEnabled;return {auto_cleanup_enabled:cleanupEnabled};},
        sync_queue_status:()=>({available:true,pending:2,retrying:1,conflicts:showConflict?1:0,deferred:0,completed:5,message:'测试队列',paused,worker_busy:workerBusy,conflict_actions:showConflict?[conflict]:[]}),
        preview_conflict_overwrite:()=>{if(workerBusy)throw Error('worker busy');return {nonce:'fixture-preview',local_size_bytes:128,remote_size_bytes:64};},
        confirm_conflict_overwrite:()=>{if(workerBusy)throw Error('worker busy');showConflict=false;},
        cancel_conflict_overwrite:()=>{},
        toggle_sync_pause:()=>{paused=!paused;},
        retry_sync_pending:()=>{},
        pending_device_pairing:()=>pendingPairing,
        trusted_devices:()=>paired?[{label:deviceLabel,node_id:trustedNode,list:true,download:true,upload:false,last_access_seconds_ago:12,active_download_requests:1}]:[],
        pairing_snapshot:()=>({pending:pendingPairing,devices:paired?[{label:deviceLabel,node_id:trustedNode,list:true,download:true,upload:false,last_access_seconds_ago:12,active_download_requests:1}]:[]}),
        approve_device_pairing:({requestId})=>{if(pendingPairing?.request_id!==requestId)throw Error('wrong request');pendingPairing.approved=true;},
        deny_device_pairing:({requestId})=>{if(pendingPairing?.request_id!==requestId)throw Error('wrong request');pendingPairing=null;},
        rename_trusted_device:({nodeId,label})=>{if(nodeId!==trustedNode)throw Error('wrong node');deviceLabel=label;},
        get_relay_state:()=>({active_url:activeRelay,saved_url:savedRelay,node_id:'fixture-public-id',online:relayOnline,restart_revision:!readOnly&&relayRevision>0&&savedRelay!==activeRelay?relayRevision:null}),
        save_relay_settings:({relayUrl})=>{if(readOnly||relayUrl.startsWith('http:'))throw Error('invalid private relay');if(relayUrl!==savedRelay){savedRelay=relayUrl;relayRevision++;}return savedRelay;},
        restart_client:({revision,confirmed})=>{if(!confirmed||revision!==relayRevision||savedRelay===activeRelay)throw Error('stale restart');if(restartBlocked)throw Error('还有后台任务正在处理，请稍后重试；未重启');},
        generate_lan_qr:()=>({svg:'<svg viewBox="0 0 40 40"><rect width="40" height="40" fill="black"/></svg>',payload:{fixture:'not-a-credential'}}),
        list_archive_devices:()=>ux41?[{id:'fixture-archive-long',label:longName,permissions:{read:true,upload:true,delete:false,history_read:true,history_restore:false}}]:[],
        issue_archive_device:()=>({token:fixtureToken,device:{id:'fixture-device'},qr_svg:'<svg viewBox="0 0 40 40"><rect width="40" height="40" fill="black"/></svg>',expires_at:Math.floor(Date.now()/1000)+qrExpirySecs}),
        delete_server_file:()=>{deleted=true;return quota;},
        cancel_history_restore:()=>{purgeNonce=null;},
        list_archive_history:({after,path})=>ux33?{...historyQuota(),total_records:3,versions:after?[{...archivedVersion,id:'second-old',reason:'restore'}]:[{...archivedVersion,reason:'delete'}, {...archivedVersion,id:'cleanup-old',reason:'cleanup'}],next_after:after?null:'fixture-next'}:({versions:historyPurged?[]:[archivedVersion],...historyQuota(),next_after:null}),
        preview_history_purge:({id})=>{
          if(historyPurged||id!==archivedVersion.id)throw Error('wrong history preview');
          purgeNonce='fixture-purge-'+(++previewSerial);
          return {version:archivedVersion,nonce:purgeNonce};
        },
        purge_history_version:({nonce})=>{
          if(!purgeNonce||nonce!==purgeNonce||historyPurged)throw Error('missing confirmation');
          purgeNonce=null;historyPurged=true;return historyQuota();
        },
      };
      window.__fixture={calls, longName, pendingNode, requestLongPair:(id)=>{paired=true;pendingPairing={request_id:id,node_id:pendingNode,label:longName,approved:false};}, allowRestart:()=>{restartBlocked=false;}, delayList:()=>{delayList=true;}, emit:(event,payload)=>listeners[event]?.({payload}), emitUpdate, failUpdate:()=>finishUpdate?.(),
        fail:()=>{serverFailed=true;listFailed=true;relayOnline=false;}, relayConnected:()=>{relayOnline=true;}, approve:()=>{paired=true;}, reviewConflict:(busy)=>{showConflict=true;workerBusy=busy;},requestPair:()=>{paired=false;pendingPairing={request_id:'fixture-request',node_id:'fixture-public-id',label:'我的手机',approved:false};},claimPair:()=>{paired=true;pendingPairing=null;},shortQr:()=>{qrExpirySecs=2;},failCleanup:()=>{cleanupFail=true;},archiveFolders:(shown)=>{includeArchiveFolder=shown;},downloadOutcome:(value)=>{downloadOutcome=value;}};
      window.__TAURI__={core:{invoke:async(cmd,args)=>{calls.push({cmd,args});if(!(cmd in data))throw Error('unexpected fixture command: '+cmd);return data[cmd](args);}},
        event:{listen:async(event,fn)=>{listeners[event]=fn;return ()=>delete listeners[event];}}};
    });
    await page.goto(url+'/');
    await page.locator('#metricFiles').filter({hasText:'2'}).waitFor();
    await page.locator('#metricDevices').filter({hasText:'1'}).waitFor();
    await page.locator('#metricTasks').filter({hasText:'2'}).waitFor();
    await page.locator('#overviewConnection').filter({hasText:'存档服务已验证'}).waitFor();
    assert.equal(await page.locator('#overviewPath').textContent(),'D:/fixture/Documents');
    assert.equal(await page.locator('#page-files').isVisible(),false);
    // Test-only CJK fallback for screenshots on minimal Linux runners; native
    // Windows uses its normal full system fonts and no font is bundled here.
    const mock = await fs.readFile(path.resolve(appRoot,'../../M4_UI_PROTOTYPE.html'),'utf8');
    const face = mock.match(/@font-face\{font-family:"DocSync Prototype CJK";[^}]+\}/)?.[0];
    if(face){await page.addStyleTag({content:face+' body{font-family:"Segoe UI","DocSync Prototype CJK",sans-serif}'});await page.evaluate(()=>document.fonts.ready);}
    await page.screenshot({path:'/tmp/desktop-ui-light.png',fullPage:true});
    await page.getByRole('button',{name:'打开文件',exact:true}).click();
    await page.locator('#page-files').waitFor();
    await page.locator('#localFileSearch').fill('路线图');
    assert.equal(await page.locator('#fileListBody tr[data-file-row]:visible').count(),1);
    await page.locator('#localFileSearch').fill('no-result');
    await page.locator('#fileListBody tr[data-filter-empty]').waitFor();
    await page.locator('#localFileSearch').clear();
    assert.equal(await page.locator('#fileListBody tr[data-file-row]:visible').count(),1);
    await page.locator('#fileListBody tr[data-folder-row] button').filter({hasText:'nested'}).click();
    await page.locator('#fileListBody tr[data-file-row]').filter({hasText:'会议纪要.docx'}).waitFor();
    await page.getByRole('button',{name:'定位文件',exact:true}).click();
    assert.deepEqual(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='locate_shared_file').at(-1)?.args),{path:'nested/会议纪要.docx'});
    await page.locator('#localBreadcrumb button').filter({hasText:'共享根目录'}).click();
    await page.locator('#openSharedRootBtn').click();
    assert.deepEqual(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='locate_shared_file').at(-1)?.args),{path:null});
    // Archive folder navigation + search is entirely client side.
    await page.evaluate(()=>window.__fixture.archiveFolders(true));await page.locator('#refreshServerFilesBtn').click();
    await page.locator('#serverFileListBody tr[data-folder-row] button').filter({hasText:'项目'}).click();
    await page.locator('#serverFileListBody tr[data-file-row]').filter({hasText:'嵌套报告.pdf'}).waitFor();
    await page.locator('#archiveFileSearch').fill('archive.pdf');
    await page.locator('#serverFileListBody tr[data-file-row]').filter({hasText:'archive.pdf'}).waitFor();
    await page.locator('#archiveBreadcrumb button').filter({hasText:'存档根目录'}).click();
    await page.evaluate(()=>window.__fixture.archiveFolders(false));await page.locator('#refreshServerFilesBtn').click();
    await page.locator('#serverFileListBody button[data-del]').waitFor();
    const download=page.getByRole('button',{name:'下载到本地',exact:true});
    await download.click();await page.locator('#archiveDownloadStatus').filter({hasText:'已取消选择'}).waitFor();
    await page.evaluate(()=>window.__fixture.downloadOutcome('success'));await download.click();await page.locator('#archiveDownloadStatus').filter({hasText:'已通过 SHA-256 校验并保存'}).waitFor();
    await page.evaluate(()=>window.__fixture.downloadOutcome('failure'));await download.click();await page.locator('#archiveDownloadStatus').filter({hasText:'完整性校验失败'}).waitFor();
    assert.deepEqual(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='download_archive_to_local').map(c=>c.args)),[{path:'archive.pdf'},{path:'archive.pdf'},{path:'archive.pdf'}]);
    console.log('PASS #32 P1 virtual folder browse/search, exact native locate and verified archive download result/cancel/failure UI');
    page.once('dialog',d=>d.dismiss());await page.locator('#serverFileListBody button[data-del]').click();
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='delete_server_file').length),0);
    page.once('dialog',d=>d.accept());await page.locator('#serverFileListBody button[data-del]').click();
    await page.locator('#serverFileListBody').filter({hasText:'服务器暂无存档'}).waitFor();
    await page.locator('#historyRefresh').click();
    await page.locator('#historyStatus').filter({hasText:'全部 1 个版本'}).waitFor();
    const previewPurge=page.getByRole('button',{name:'预览永久删除',exact:true});
    await previewPurge.click();
    await page.locator('#historyPreviewText').filter({hasText:'此历史版本将不可恢复'}).waitFor();
    assert.equal(await page.locator('#historyRestore').isVisible(),false);
    assert.equal(await page.locator('#historyPurge').isVisible(),true);
    await page.locator('#historyCancel').click();
    await page.locator('#historyPreview').waitFor({state:'hidden'});
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='purge_history_version').length),0);
    await previewPurge.click();
    await page.locator('#historyPurge').click();
    await page.locator('#historyStatus').filter({hasText:'历史版本已永久删除。'}).waitFor();
    assert.match(await page.locator('#historyStatus').textContent(),/0 B \/ .*全部 0 个版本/);
    const purgeCalls=await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='purge_history_version'));
    assert.deepEqual(purgeCalls,[{cmd:'purge_history_version',args:{nonce:'fixture-purge-2'}}]);
    // A current-file deletion occurred earlier; purge must not call it again.
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='delete_server_file').length),1);
    await page.getByRole('navigation',{name:'应用导航'}).getByRole('button',{name:'传输',exact:true}).click();
    await page.locator('#pauseSyncBtn').click();
    await page.locator('#pauseSyncBtn').filter({hasText:'恢复同步'}).waitFor();
    // #27: UI must not offer conflict operations while the real backend says
    // its worker is busy. The backend also defends the actual admission race.
    await page.evaluate(()=>window.__fixture.reviewConflict(true));
    const conflicts=page.locator('#conflictActions');
    const overwrite=conflicts.getByRole('button',{name:'预览并覆盖远端',exact:true});
    await overwrite.waitFor();
    await page.waitForFunction(()=>document.querySelector('#conflictActions button')?.disabled===true);
    assert.equal(await overwrite.isEnabled(),false);
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(x=>x.cmd==='confirm_conflict_overwrite').length),0);
    await page.locator('#syncQueueStatus').filter({hasText:'冲突操作暂不可用'}).waitFor();
    await page.evaluate(()=>window.__fixture.reviewConflict(false));
    await page.waitForFunction(()=>[...document.querySelectorAll('#conflictActions button')].some(b=>b.textContent==='预览并覆盖远端'&&!b.disabled));
    await overwrite.click();
    const confirm=conflicts.getByRole('button',{name:'确认覆盖远端',exact:true});
    await confirm.waitFor();
    await page.evaluate(()=>window.__fixture.reviewConflict(true));
    await page.waitForFunction(()=>[...document.querySelectorAll('#conflictActions button')].some(b=>b.textContent==='确认覆盖远端'&&b.disabled));
    assert.equal(await confirm.isEnabled(),false);
    await conflicts.getByRole('button',{name:'取消',exact:true}).click();
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(x=>x.cmd==='confirm_conflict_overwrite').length),0);
    await page.evaluate(()=>window.__fixture.reviewConflict(false));
    await page.waitForFunction(()=>[...document.querySelectorAll('#conflictActions button')].some(b=>b.textContent==='预览并覆盖远端'&&!b.disabled));
    await overwrite.click();
    await confirm.click();
    await confirm.waitFor({state:'detached'});
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(x=>x.cmd==='confirm_conflict_overwrite').length),1);
    console.log('PASS conflict operation UI disables busy admission, permits cancellation, never confirms by itself');

    await page.evaluate(()=>window.__fixture.emit('upload-progress',{relative_path:'fixture.zip',total_bytes:134217728,acknowledged_bytes:33554432,resumed_bytes:16777216,phase:'receiving'}));
    await page.locator('#transferProgressBar').waitFor();
    assert.equal(await page.locator('#transferProgressBar').evaluate(e=>e.value),33554432);
    assert.equal(await page.locator('#transferProgressBar').evaluate(e=>e.max),134217728);
    assert.equal(await page.locator('#transferProgressArea').getAttribute('data-phase'),'receiving');
    assert.match(await page.locator('#transferProgressText').textContent(),/32.00 MB \/ 128.00 MB/);
    await page.locator('#themeMode').selectOption('dark');assert.equal(await page.locator('html').getAttribute('data-theme'),'dark');
    await page.screenshot({path:'/tmp/desktop-ui-dark.png',fullPage:true});
    await page.getByRole('navigation',{name:'应用导航'}).getByRole('button',{name:'设备',exact:true}).click();
    const deviceRows=page.locator('#trustedDeviceList');await deviceRows.filter({hasText:'正在处理 1 个下载请求'}).waitFor();
    page.once('dialog',d=>d.dismiss());await deviceRows.getByRole('button',{name:'修改备注'}).click();
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='rename_trusted_device').length),0);
    page.once('dialog',d=>d.accept('  中文新备注  '));await deviceRows.getByRole('button',{name:'修改备注'}).click();
    await deviceRows.filter({hasText:'中文新备注'}).waitFor();
    assert.deepEqual(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='rename_trusted_device').map(c=>c.args)),[{nodeId:'fixture-public-id',label:'中文新备注'}]);
    assert.match(await deviceRows.textContent(),/可浏览.*可下载.*不可回传/);
    console.log('PASS #32 P1 rename cancel/confirm and authenticated activity display');
    assert.equal(await page.locator('#qrDetails').isVisible(),false);
    await page.locator('#genQrBtn').click();await page.locator('#qrDetails').waitFor();
    assert.equal(await page.locator('#qrPayload').isVisible(),false);
    await page.getByRole('navigation',{name:'应用导航'}).getByRole('button',{name:'设置',exact:true}).click();
    assert.equal(await page.locator('#serverUrl').isVisible(),false);
    // The native checker owns state, including first-run updates. Seeing a red
    // dot does not download or install, and no URL goes into the install IPC.
    await page.locator('#desktopUpdateStatus').filter({hasText:'已是当前正式版本'}).waitFor();
    assert.equal(await page.locator('#settingsUpdateDot').isVisible(),false);
    await page.evaluate(()=>window.__fixture.emitUpdate({phase:'available',latest_version:'0.1.2',message:'发现新版本，可下载安装并自动重启'}));
    await page.locator('#settingsUpdateDot').waitFor();
    await page.locator('#desktopUpdateLatest').filter({hasText:'0.1.2'}).waitFor();
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(x=>x.cmd==='install_desktop_update').length),0);
    await page.locator('#desktopUpdateCheck').click();
    await page.locator('#desktopUpdateInstall:enabled').waitFor();
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(x=>x.cmd==='install_desktop_update').length),0);
    await page.locator('#desktopUpdateInstall').click();
    await page.locator('#desktopUpdateProgress').waitFor();
    assert.deepEqual(await page.evaluate(()=>window.__fixture.calls.filter(x=>x.cmd==='install_desktop_update')), [{cmd:'install_desktop_update',args:{expectedVersion:'0.1.2'}}]);
    assert.equal(await page.locator('#desktopUpdateBar').evaluate(e=>e.value/e.max),.25);
    assert.equal(await page.locator('#desktopUpdateCheck').isEnabled(),false);
    assert.equal(await page.locator('#desktopUpdateInstall').isVisible(),false);
    await page.evaluate(()=>window.__fixture.failUpdate());
    await page.locator('#desktopUpdateStatus').filter({hasText:'签名或版本验证失败'}).waitFor();
    await page.locator('#desktopUpdateInstall:enabled').waitFor();
    await page.evaluate(()=>window.__fixture.emitUpdate({phase:'disabled',latest_version:null,message:'当前构建未配置更新签名公钥'}));
    await page.locator('#settingsUpdateDot').waitFor({state:'hidden'});
    assert.equal(await page.locator('#desktopUpdateInstall').isVisible(),false);
    assert.equal(await page.locator('#desktopUpdateCheck').isEnabled(),false);
    console.log('PASS desktop update: native red dot, explicit exact-version install only, download progress, signature rejection and unsigned build disabled');
    const diagnostic=page.locator('#diagnosticText');
    await page.locator('#diagnosticRefresh').click();
    await page.waitForFunction(()=>document.getElementById('diagnosticText').value.includes('已配置，最近检查未连通'));
    const firstDiagnostic=await diagnostic.inputValue();
    assert.match(firstDiagnostic,/可信设备：1/);
    assert.match(firstDiagnostic,/存档授权：最近验证通过/);
    assert.match(firstDiagnostic,/同步任务：已暂停/);
    for (const forbidden of ['D:/fixture','mock.invalid','private-relay.invalid','fixture-public-id','产品路线图','会议纪要','archive.pdf','fixture.zip','我的手机','中文新备注','测试队列','not-a-credential']) {
      assert.equal(firstDiagnostic.includes(forbidden),false,forbidden);
    }
    // Simulate explicit clipboard permission failure; never claim copied.
    await page.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async()=>{throw Error('denied')}}}));
    await page.locator('#diagnosticCopy').click();
    await page.locator('#diagnosticStatus').filter({hasText:'手动复制'}).waitFor();
    assert.equal(await diagnostic.evaluate(e=>e.selectionEnd-e.selectionStart),firstDiagnostic.length);
    // User-triggered successful copy contains only the safe snapshot.
    await page.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async text=>{window.__copiedDiagnostic=text;}}}));
    await page.locator('#diagnosticCopy').click();
    await page.locator('#diagnosticStatus').filter({hasText:'已复制脱敏诊断'}).waitFor();
    assert.equal(await page.evaluate(()=>window.__copiedDiagnostic),firstDiagnostic);
    await page.evaluate(()=>window.__fixture.relayConnected());
    await page.locator('#diagnosticRefresh').click();
    await page.waitForFunction(()=>document.getElementById('diagnosticText').value.includes('最近检查已连通'));
    await page.locator('details.advanced > summary').click();
    await page.locator('#serverUrl').waitFor();
    assert.equal(await page.locator('#authToken').inputValue(),'');
    await page.evaluate(()=>window.__fixture.fail());
    await page.getByRole('navigation',{name:'应用导航'}).getByRole('button',{name:'概览',exact:true}).click();
    await page.locator('#overviewRefresh').click();
    await page.locator('#overviewConnection').filter({hasText:'存档暂不可用'}).waitFor();
    await page.locator('#metricFiles').filter({hasText:'—'}).waitFor();
    await page.getByRole('navigation',{name:'应用导航'}).getByRole('button',{name:'设置',exact:true}).click();
    await page.locator('#diagnosticRefresh').click();
    await page.waitForFunction(()=>document.getElementById('diagnosticText').value.includes('存档授权：最近验证失败')&&document.getElementById('diagnosticText').value.includes('已配置，最近检查未连通'));
    const failedDiagnostic=await diagnostic.inputValue();
    assert.match(failedDiagnostic,/存档空间：未验证/);
    assert.doesNotMatch(failedDiagnostic,/fixture offline|fixture list failed|invalid|fixture-public-id/);
    console.log('PASS diagnostic allowlist, configured versus connected, failure invalidation, explicit clipboard and manual fallback');

    await page.setViewportSize({width:540,height:800});
    assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=540),true);
    const narrowNav=page.getByRole('navigation',{name:'应用导航'});
    await narrowNav.getByRole('button',{name:'文件',exact:true}).focus();
    await page.keyboard.press('Enter');
    assert.equal(await narrowNav.getByRole('button',{name:'文件',exact:true}).getAttribute('aria-current'),'page');
    assert.deepEqual(errors,[]);
    // Fresh first run: native chooser cancellation and selected path must
    // never change the shared root until the user explicitly confirms.
    await page.setViewportSize({width:900,height:700});
    await page.goto(url+'/?fresh=1');
    await page.locator('#onboarding').waitFor();
    await page.locator('#stepFolder[aria-current=step]').waitFor();
    await page.locator('#wizardBrowse').click();
    await page.locator('#wizardMessage').filter({hasText:'已取消，未修改共享配置'}).waitFor();
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='set_shared_directory').length),0);
    await page.locator('#wizardBrowse').click();
    await page.locator('#wizardPath').filter({hasText:'D:/fixture/NewDocs'}).waitFor();
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='set_shared_directory').length),0);
    await page.locator('#wizardCancel').click();
    assert.equal(await page.locator('#wizardDraft').isVisible(),false);
    await page.locator('#wizardBrowse').click();
    await page.locator('#wizardDraft').waitFor();
    await page.locator('#wizardSave').click();
    await page.locator('#stepPair[aria-current=step]').waitFor();
    assert.equal(await page.locator('#overviewPath').textContent(),'D:/fixture/NewDocs');
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='set_shared_directory').length),1);
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='fetch_server_quota').length),0);
    await page.locator('#wizardPairBtn').click();
    await page.locator('#qrDetails').waitFor();
    assert.equal(await page.locator('#page-devices').isVisible(),true);
    await page.evaluate(()=>window.__fixture.approve());
    await page.getByRole('navigation',{name:'应用导航'}).getByRole('button',{name:'概览',exact:true}).click();
    await page.locator('#stepDone[aria-current=step]').waitFor({timeout:10000});
    await page.locator('#onboardingFinish').click();
    assert.equal(await page.locator('#onboarding').isVisible(),false);
    // A damaged/locked config may not even enter the pick-and-save UI.
    await page.goto(url+'/?fresh=1&readonly=1');
    await page.locator('#onboarding').waitFor();
    await page.locator('#configReadOnlyNotice').waitFor();
    assert.equal(await page.locator('#wizardBrowse').isEnabled(),false);
    assert.equal(await page.locator('#wizardSave').isEnabled(),false);
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='set_shared_directory').length),0);
    assert.deepEqual(errors,[]);
    // Fresh user: archive sections guide rather than invoking any archive IPC.
    await page.goto(url+'/?fresh=1');
    await page.locator('#overviewConnection').filter({hasText:'纯局域网'}).waitFor();
    const nav=page.getByRole('navigation',{name:'应用导航'});
    const archiveCalls=()=>page.evaluate(()=>window.__fixture.calls.filter(c=>/^(fetch_server_quota|list_server_files|list_archive_history|sync_queue_status|list_archive_devices|issue_archive_device|get_server_cleanup_settings|set_server_cleanup_settings)$/.test(c.cmd)).length);
    await nav.getByRole('button',{name:'文件',exact:true}).click();
    await page.locator('#page-files [data-archive-guide]').first().filter({hasText:'纯局域网'}).waitFor();
    assert.equal(await page.locator('#refreshServerFilesBtn').isEnabled(),false);
    await nav.getByRole('button',{name:'传输',exact:true}).click();
    await page.locator('#page-transfer [data-archive-guide]').filter({hasText:'纯局域网'}).waitFor();
    assert.equal(await page.locator('#syncNowBtn').isEnabled(),false);
    await nav.getByRole('button',{name:'设备',exact:true}).click();
    await page.locator('#page-devices [data-archive-guide]').filter({hasText:'纯局域网'}).waitFor();
    assert.equal(await page.locator('#issueArchiveBtn').isEnabled(),false);
    assert.equal(await archiveCalls(),0);
    await page.evaluate(()=>window.__fixture.requestPair());
    await page.getByRole('button',{name:'批准浏览和下载',exact:true}).click();
    await page.locator('#pairStatus').filter({hasText:'等待手机领取授权'}).waitFor();
    await page.evaluate(()=>window.__fixture.claimPair());
    await page.locator('#pairStatus').filter({hasText:'手机已领取授权'}).waitFor();
    assert.match(await page.locator('#trustedDeviceList').textContent(),/可浏览.*可下载.*不可回传/);
    assert.equal(await archiveCalls(),0);
    await page.locator('#page-devices [data-open-archive-settings]').click();
    await page.locator('#serverUrl').waitFor();
    assert.equal(await page.locator('#cleanupToggle').isEnabled(),false);
    await page.locator('#serverUrl').fill('https://mock.invalid');
    await page.locator('#authToken').fill('synthetic-admin-fixture-only');
    await page.locator('#saveServerBtn').click();
    await page.locator('#cleanupToggle:enabled').waitFor();
    // Enabling dangerous cleanup requires consent; cancellation never changes server.
    page.once('dialog',d=>d.dismiss());await page.locator('#cleanupToggle').click();
    assert.equal(await page.locator('#cleanupToggle').isChecked(),false);
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='set_server_cleanup_settings').length),0);
    page.once('dialog',d=>d.accept());await page.locator('#cleanupToggle').click();
    await page.locator('#syncLog').filter({hasText:'已开启服务器自动清理'}).waitFor();
    assert.equal(await page.locator('#cleanupToggle').isChecked(),true);
    await page.locator('#cleanupToggle').click();
    await page.locator('#syncLog').filter({hasText:'已关闭自动清理'}).waitFor();
    assert.equal(await page.locator('#cleanupToggle').isChecked(),false);
    await page.evaluate(()=>window.__fixture.failCleanup());
    page.once('dialog',d=>d.accept());await page.locator('#cleanupToggle').click();
    await page.locator('#syncLog').filter({hasText:'更新清理策略未确认'}).waitFor();
    assert.equal(await page.locator('#cleanupToggle').isChecked(),false);
    assert.equal(await page.locator('#cleanupToggle').isEnabled(),false);
    // Independent archive QR is only shown on requested toggle, and cleared by
    // navigation, absolute expiry and explicit action; no test screenshot with a token.
    await nav.getByRole('button',{name:'设备',exact:true}).click();
    await page.locator('#archiveDeviceLabel').fill('测试手机');
    await page.locator('#issueArchiveBtn').click();
    await page.locator('#archiveIssued').waitFor();
    assert.equal(await page.locator('#archiveQrBox').isVisible(),false);
    assert.equal(await page.locator('#archiveIssuedToken').getAttribute('type'),'password');
    await page.locator('#showArchiveQrBtn').click();
    await page.locator('#archiveQrBox svg').waitFor();
    assert.equal(await page.locator('#archiveIssuedToken').getAttribute('type'),'password');
    await page.locator('#revealArchiveBtn').click();
    assert.equal(await page.locator('#archiveQrBox svg').count(),0);
    await page.locator('#showArchiveQrBtn').click();
    await nav.getByRole('button',{name:'文件',exact:true}).click();
    assert.equal(await page.locator('#archiveIssuedToken').inputValue(),'');
    assert.equal(await page.locator('#archiveQrBox svg').count(),0);
    await nav.getByRole('button',{name:'设备',exact:true}).click();
    await page.evaluate(()=>window.__fixture.shortQr());
    await page.locator('#issueArchiveBtn').click();
    await page.locator('#archiveIssued').waitFor();
    await page.locator('#showArchiveQrBtn').click();
    await page.locator('#archiveQrBox svg').waitFor();
    await page.locator('#archiveIssued').waitFor({state:'hidden',timeout:4000});
    assert.equal(await page.locator('#archiveIssuedToken').inputValue(),'');
    assert.equal(await page.locator('#archiveQrBox svg').count(),0);
    assert.deepEqual(errors,[]);
    // #33 actual frontend, fresh fixture with all six visible semantic file types.
    await page.setViewportSize({width:1100,height:800});
    await page.goto(url+'/?ux33=1');
    await page.locator('#metricFiles').filter({hasText:'7'}).waitFor();
    await page.locator('#connectionCapsule').filter({hasText:'存档最近验证通过'}).waitFor();
    await page.locator('#syncCapsule').filter({hasText:'待重试 1'}).waitFor();
    await page.keyboard.press('Control+f');
    assert.equal(await page.locator('#localFileSearch').evaluate(e=>e===document.activeElement),true);
    await page.locator('#fileListBody td[data-type=image] .file-icon').waitFor();
    for(const kind of ['document','sheet','image','zip','media','code','folder']){
      assert.equal(await page.locator('#fileListBody .file-icon.'+kind).count(),1);
    }
    const rows=()=>page.locator('#fileListBody tr[data-file-row] .file-name>span:first-of-type').allTextContents();
    await page.locator('#localFileSort').selectOption('name-asc');
    assert.deepEqual((await rows()).slice(0,5),['a-image.png','b-sheet.xlsx','c-audio.mp3','d-log.md','z-archive.zip']);
    await page.locator('#localFileSort').selectOption('size-asc');
    assert.equal((await rows())[0],'b-sheet.xlsx');
    await page.locator('#localFileSort').selectOption('size-desc');
    assert.equal((await rows())[0],'产品路线图.pdf');
    await page.locator('#localFileSort').selectOption('modified-asc');
    assert.equal((await rows())[0],'d-log.md');
    await page.locator('#localFileSort').selectOption('modified-desc');
    assert.equal((await rows())[0],'产品路线图.pdf');
    await page.locator('#localFileType').selectOption('image');
    assert.deepEqual(await rows(),['a-image.png']);
    await page.locator('#localFileSearch').fill('产品');
    await page.locator('#fileListBody [data-filter-empty] button').click();
    assert.equal(await page.locator('#localFileType').inputValue(),'all');
    assert.equal(await page.locator('#localFileSearch').inputValue(),'');
    await page.locator('#localFileType').selectOption('document');
    assert.equal((await rows()).length,2);
    await page.locator('#fileListBody tr[data-folder-row] button').click();
    assert.deepEqual(await rows(),['会议纪要.docx']);
    await page.locator('#localBreadcrumb button').filter({hasText:'共享根目录'}).click();
    await page.locator('#localFileType').selectOption('all');
    // F5 calls IPC on active page and shows real pending state; never reloads WebView.
    await page.evaluate(()=>window.__fixture.delayList());
    const beforeRefresh=await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='list_shared_files').length);
    await page.keyboard.press('F5');
    await page.locator('#fileListBody[aria-busy=true] .loading-state').waitFor();
    await page.locator('#fileListBody td[data-type=image]').waitFor();
    assert.ok(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='list_shared_files').length)>beforeRefresh);
    await page.locator('#archiveFileSearch').focus();
    await page.keyboard.press('Control+f');assert.equal(await page.locator('#archiveFileSearch').evaluate(e=>e===document.activeElement),true);
    await page.locator('#archiveFileType').selectOption('image');
    await page.locator('#serverFileListBody [data-filter-empty] button').click();
    await page.locator('#serverFileListBody tr[data-file-row]').getByRole('button',{name:'查看历史',exact:true}).click();
    await page.locator('#historyBody').filter({hasText:'回收站·手动删除'}).waitFor();
    assert.deepEqual(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='list_archive_history').at(-1).args),{after:null,path:'archive.pdf'});
    await page.locator('#historyCategory').selectOption('old');
    await page.locator('#historyBody').filter({hasText:'本页无匹配历史'}).waitFor();
    assert.equal(await page.locator('#historyMore').isVisible(),true);
    await page.locator('#historyMore').click();
    await page.locator('#historyBody').filter({hasText:'恢复前版本'}).waitFor();
    await page.locator('#historyCategory').selectOption('trash');
    await page.locator('#historyBody').filter({hasText:'本页无匹配历史'}).waitFor();
    await page.locator('#historyCategory').selectOption('all');
    await page.locator('#historyRefresh').click();
    await page.locator('#historyBody').filter({hasText:'回收站·手动删除'}).waitFor();
    await page.locator('#historyBody button').filter({hasText:'预览永久删除'}).first().click();
    await page.locator('#historyPreview').waitFor();
    await page.keyboard.press('Escape');
    await page.locator('#historyPreview').waitFor({state:'hidden'});
    assert.equal(await page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='purge_history_version').length),0);
    await page.evaluate(()=>window.__fixture.emit('sync-status',{state:'error',message:'fixture-private-error'}));
    await page.locator('#toastStack').filter({hasText:'同步遇到错误'}).waitFor();
    assert.doesNotMatch(await page.locator('#toastStack').textContent(),/fixture-private-error/);
    await page.evaluate(()=>window.__fixture.emit('sync-status',{state:'synced',message:'fixture-private-file.pdf'}));
    await page.locator('#toastStack').filter({hasText:'服务器已确认一次同步'}).waitFor();
    assert.doesNotMatch(await page.locator('#toastStack').textContent(),/fixture-private-file/);
    assert.equal(await page.locator('#syncCapsule').textContent(),'待重试 1'); // event ≠ queue drained
    const fileNav=page.getByRole('navigation',{name:'应用导航'});
    await fileNav.getByRole('button',{name:'概览',exact:true}).focus();
    await page.keyboard.press('Tab');assert.equal(await fileNav.getByRole('button',{name:'文件',exact:true}).evaluate(e=>e===document.activeElement),true);
    await page.keyboard.press('Enter');
    await page.locator('#fileListBody td[data-type=image]').waitFor();
    for(const theme of ['light','dark']){
      await page.locator('#themeMode').selectOption(theme);
      await page.setViewportSize({width:400,height:760});
      assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=400));
      assert.equal(await page.locator('#localFileSort').getAttribute('aria-label'),'本地文件排序');
      await page.locator('#localFileSearch').focus();
      assert.ok(await page.locator('#localFileSearch').evaluate(e=>getComputedStyle(e).outlineStyle!=='none'));
    }
    // Keyboard focus is preserved through repeated real snapshot polls.
    await fileNav.getByRole('button',{name:'设备',exact:true}).click();
    const renameButton=page.locator('#trustedDeviceList').getByRole('button',{name:'修改备注',exact:true});
    await renameButton.focus();
    await page.waitForTimeout(2300);
    assert.equal(await renameButton.evaluate(e=>e===document.activeElement),true);
    await page.keyboard.press('Control+f');
    await page.locator('#fileListBody td[data-type=image]').waitFor();
    const enlarged=await page.addStyleTag({content:'body{font-size:21px} .card h3{font-size:24px} .status,.muted,.file-toolbar,th,table,.shortcut-hint{font-size:18px}'});
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=400));
    await enlarged.evaluate(e=>e.remove());
    assert.deepEqual(errors,[]);
    console.log('PASS #33 file types, sort both directions, filter/search, loading, history page categories, file shortcut, toast redaction, status capsules, keyboard and narrow themes');
    // P2 relay UI: no restart before a successful changed save, no restart
    // on cancellation/invalid save/reverted config, exact revision on confirm.
    await page.setViewportSize({width:1100,height:800});
    await page.goto(url+'/');
    await page.locator('#metricDevices').filter({hasText:'1'}).waitFor();
    const p2nav=page.getByRole('navigation',{name:'应用导航'});
    await p2nav.getByRole('button',{name:'设备',exact:true}).click();
    const uploadFuture=page.getByLabel('手机回传（尚未开放）',{exact:true});
    assert.equal(await uploadFuture.isEnabled(),false);
    assert.equal(await uploadFuture.isChecked(),false);
    assert.equal(await page.getByLabel('下载（现有授权）',{exact:true}).isChecked(),true);
    await p2nav.getByRole('button',{name:'设置',exact:true}).click();
    await page.locator('details.advanced>summary').click();
    const restart=page.locator('#restartRelayBtn');
    const restartCalls=()=>page.evaluate(()=>window.__fixture.calls.filter(c=>c.cmd==='restart_client').map(c=>c.args));
    assert.equal(await restart.isVisible(),false);
    await page.locator('#saveRelayBtn').click(); // same persisted address
    await page.locator('#relayStatus').filter({hasText:'尚未连接'}).waitFor();
    assert.equal(await restart.isVisible(),false);
    await page.locator('#relayUrl').fill('http://invalid.test');
    await page.locator('#saveRelayBtn').click();
    await page.locator('#relayStatus').filter({hasText:'保存失败'}).waitFor();
    assert.equal(await restart.isVisible(),false);
    assert.deepEqual(await restartCalls(),[]);
    await page.locator('#relayUrl').fill('https://new-private.invalid');
    await page.locator('#saveRelayBtn').click();
    await restart.waitFor();assert.equal(await restart.isEnabled(),true);
    assert.deepEqual(await restartCalls(),[]); // save ≠ restart
    page.once('dialog',d=>d.dismiss());await restart.click();
    assert.deepEqual(await restartCalls(),[]);
    // Returning to active URL removes pending relaunch, even after a save.
    await page.locator('#relayUrl').fill('https://private-relay.invalid');await page.locator('#saveRelayBtn').click();
    await page.locator('#relayStatus').filter({hasText:'尚未连接'}).waitFor();
    assert.equal(await restart.isVisible(),false);
    await page.locator('#relayUrl').fill('https://another-private.invalid');await page.locator('#saveRelayBtn').click();
    await restart.waitFor();
    page.once('dialog',d=>d.accept());await restart.click();
    await page.locator('#relayStatus').filter({hasText:'还有后台任务正在处理'}).waitFor();
    assert.deepEqual(await restartCalls(),[{revision:3,confirmed:true}]);
    assert.equal(await restart.isEnabled(),true);
    // Unsaved edits invalidate the UI action and cannot use a stale revision.
    await page.locator('#relayUrl').fill('https://unsaved.invalid');
    assert.equal(await restart.isVisible(),false);
    await page.locator('#relayUrl').fill('https://another-private.invalid');
    await page.locator('#refreshRelayBtn').click();await restart.waitFor();
    await page.evaluate(()=>window.__fixture.allowRestart());
    page.once('dialog',d=>d.accept());await restart.click();
    await page.locator('#relayStatus').filter({hasText:'已请求客户端重启'}).waitFor();
    assert.deepEqual(await restartCalls(),[{revision:3,confirmed:true},{revision:3,confirmed:true}]);
    assert.equal(await restart.isEnabled(),false);
    // Native tray emits only an allowlisted action code. Unknown strings
    // (potentially raw paths/credentials) must not produce notifications.
    await page.evaluate(()=>window.__fixture.emit('tray-action-status','private-file-token'));
    assert.doesNotMatch(await page.locator('#toastStack').textContent(),/private-file-token/);
    await page.evaluate(()=>window.__fixture.emit('tray-action-status','open_failed'));
    await page.locator('#toastStack').filter({hasText:'无法打开共享目录'}).waitFor();
    assert.deepEqual(errors,[]);
    console.log('PASS #32 P2 disabled future permission, changed relay revision, cancellation, busy retry, revert and stale edits, explicit confirmed restart, tray allowlist');
    // #41: use the real entry and synthetic long names on every page.
    await page.setViewportSize({width:1440,height:900});
    await page.goto(url+'/?ux41=1');
    if(face){await page.addStyleTag({content:face+' body{font-family:"Segoe UI","DocSync Prototype CJK",sans-serif}'});await page.evaluate(()=>document.fonts.ready);}
    await page.locator('#overviewConnection').filter({hasText:'存档服务已验证'}).waitFor();
    await page.evaluate(()=>{window.__fixture.requestLongPair('fixture-deny');window.__fixture.reviewConflict(false);});
    const nav41=page.getByRole('navigation',{name:'应用导航'});
    const navigate41=async(name)=>nav41.getByRole('button',{name,exact:true}).click();
    await navigate41('设备');
    await page.locator('#pairingFingerprint').waitFor();
    await page.locator('#refreshArchiveBtn').click();
    await page.locator('#archiveDeviceList .device-name').waitFor();
    await page.locator('#trustedDeviceList details summary').click();
    const longFixture=await page.evaluate(()=>({name:window.__fixture.longName,node:window.__fixture.pendingNode}));
    assert.equal(await page.locator('#pairingFingerprint').textContent(),longFixture.node);
    const approve41=page.locator('.pairing-actions button.primary');
    const deny41=page.locator('.pairing-actions button.danger');
    assert.equal(await approve41.textContent(),'批准浏览和下载');
    assert.equal(await deny41.textContent(),'拒绝');
    assert.notEqual(await approve41.evaluate(e=>getComputedStyle(e).backgroundColor),await deny41.evaluate(e=>getComputedStyle(e).backgroundColor));
    await navigate41('文件');
    await page.locator('#historyRefresh').click();
    await page.locator('#historyBody .warning-action').click();
    await page.locator('#historyPreview').waitFor();
    await navigate41('传输');
    await page.locator('.conflict-entry .warning-action').click();
    await page.locator('.conflict-entry .danger').waitFor();
    await navigate41('设置');
    await page.locator('details.advanced>summary').click();
    await page.locator('#relayUrl').fill('https://new-private.invalid');
    await page.locator('#saveRelayBtn').click();
    await page.locator('#restartRelayBtn.warning-action').waitFor();
    const geometry=async(label)=>{
      const failures=await page.evaluate(()=>{
        const errors=[];
        const visible=e=>e.getClientRects().length>0&&getComputedStyle(e).visibility!=='hidden';
        if(document.documentElement.scrollWidth>innerWidth+1) errors.push('horizontal overflow '+document.documentElement.scrollWidth+' / '+innerWidth);
        for(const group of document.querySelectorAll('.action-group,.row,.file-actions')){
          if(!visible(group))continue;
          const box=group.getBoundingClientRect();
          const buttons=[...group.children].filter(b=>b.tagName==='BUTTON'&&visible(b));
          for(const b of buttons){
            const r=b.getBoundingClientRect();
            if(r.left<box.left-1||r.right>box.right+1||r.top<box.top-1||r.bottom>box.bottom+1)errors.push('outside group: '+b.textContent);
            if(r.height<38)errors.push('tiny action: '+b.textContent);
            for(const other of buttons.slice(buttons.indexOf(b)+1)){
              const o=other.getBoundingClientRect();
              const xGap=Math.max(o.left-r.right,r.left-o.right),yGap=Math.max(o.top-r.bottom,r.top-o.bottom);
              if(Math.max(xGap,yGap)<9)errors.push('action collision: '+b.textContent+' / '+other.textContent+' '+xGap+' '+yGap);
            }
          }
        }
        for(const e of document.querySelectorAll('.device-name,.identity-block,.conflict-path')){
          if(visible(e)&&e.scrollWidth>e.clientWidth+1)errors.push('long-content clipping: '+e.className);
        }
        return errors;
      });
      assert.deepEqual(failures,[],label);
    };
    for(const theme of ['light','dark']){
      await page.locator('#themeMode').selectOption(theme);
      for(const width of [400,680,1080,1440]){
        await page.setViewportSize({width,height:900});
        for(const large of [false,true]){
          const size=large?await page.addStyleTag({content:'body{font-size:21px} button,input,select,summary{font-size:20px!important} .status,.muted,.file-toolbar,td,th,.identity-block{font-size:18px!important}'}):null;
          for(const name of ['概览','文件','传输','设备','设置']){
            await navigate41(name);
            if(name==='文件'){
              await page.locator('#fileListBody tr[data-file-row]').filter({hasText:longFixture.name}).waitFor();
              await page.locator('#serverFileListBody tr[data-file-row]').filter({hasText:longFixture.name}).waitFor();
              await page.locator('#historyPurge.danger').waitFor();
            }else if(name==='传输'){
              await page.locator('.conflict-entry .danger').waitFor();
            }else if(name==='设备'){
              await page.locator('#pairingFingerprint').waitFor();
              assert.equal(await page.locator('#pairingFingerprint').textContent(),longFixture.node);
              await page.locator('#archiveDeviceList .device-name').waitFor();
            }else if(name==='设置'){
              await page.locator('#restartRelayBtn.warning-action').waitFor();
            }
            await geometry([theme,width,large?'large':'normal',name].join('/'));
          }
          if(size)await size.evaluate(e=>e.remove());
        }
      }
    }
    await navigate41('设备');
    assert.equal(await page.locator('#pairingFingerprint').textContent(),longFixture.node);
    assert.equal(await page.locator('.pairing-request .device-name').textContent(),longFixture.name);
    await approve41.focus();
    await page.keyboard.press('Tab');
    assert.equal(await deny41.evaluate(e=>e===document.activeElement),true);
    await page.waitForTimeout(2300);
    assert.equal(await deny41.evaluate(e=>e===document.activeElement),true);
    await page.keyboard.press('Enter');
    await page.locator('.pairing-request').waitFor({state:'hidden'});
    await page.evaluate(()=>window.__fixture.requestLongPair('fixture-approve'));
    await approve41.waitFor();
    await approve41.focus();
    await page.keyboard.press('Enter');
    await page.locator('#pairStatus').filter({hasText:'等待手机领取授权'}).waitFor();
    assert.deepEqual(await page.evaluate(()=>window.__fixture.calls.filter(c=>['approve_device_pairing','deny_device_pairing'].includes(c.cmd))),[
      {cmd:'deny_device_pairing',args:{requestId:'fixture-deny'}},
      {cmd:'approve_device_pairing',args:{requestId:'fixture-approve'}},
    ]);
    assert.deepEqual(errors,[]);
    console.log('PASS #41 action spacing and hierarchy, 80 page layouts (4 widths × 2 themes × 2 text sizes × 5 pages), exact full synthetic fingerprint, keyboard deny/approve and polling focus');
    console.log('PASS #32 P0 LAN-only mode and guided save, pairing claim, cleanup confirmation, independent QR display and expiry');
    console.log('PASS actual desktop first use: cancelled picker, preview without mutation, explicit saved path, no archive requirement, genuine paired receipt, finish and config lock');
    console.log('PASS real desktop entry: confirmed overview, navigation, file filtering, cancel/confirm deletion, history, queue, acknowledged bytes, hidden invite/config, themes, failure and 540px layout');
  }finally{await browser.close();server.close();}
})().catch(error=>{console.error(error);process.exit(1)});
