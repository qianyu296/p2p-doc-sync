const {chromium}=require('playwright');
const assert=require('node:assert/strict');
const path=require('node:path');
(async()=>{
 const browser=await chromium.launch({...(process.env.CHROMIUM_PATH ? {executablePath:process.env.CHROMIUM_PATH} : {}),headless:true,args:['--no-sandbox']});
 const page=await browser.newPage({viewport:{width:1440,height:1000},deviceScaleFactor:1});
 await page.route("**/*",route=>{const url=route.request().url();return url.startsWith("file://")||url.startsWith("data:")?route.continue():route.abort()});
 const errors=[];page.on('pageerror',e=>errors.push(e.message));
 await page.goto('file://'+path.resolve('M4_UI_PROTOTYPE.html'));
 await page.evaluate(async()=>{await document.fonts.load('14px "DocSync Prototype CJK"','文件');await document.fonts.ready;});
 const desk=page.locator('#desktop'),phone=page.locator('#phone');
 await desk.getByRole('heading',{name:'概览',exact:true}).waitFor();
 await phone.getByRole('heading',{name:'文件',exact:true}).first().waitFor();
 await page.screenshot({path:'/tmp/m4-light.png',fullPage:true});
 await phone.getByRole('searchbox').count(); 
 await phone.locator('[data-search]').fill('路线图'); assert.equal(await phone.locator('[data-file-list] .row').count(),1);
 await phone.getByRole('button',{name:'查看 产品路线图.pdf'}).click();await phone.getByRole('dialog').waitFor();await phone.getByRole('button',{name:'下载',exact:true}).click();await phone.getByRole('button',{name:'开始下载'}).click();await phone.getByRole('progressbar').waitFor();
 await phone.getByRole('button',{name:'暂停',exact:true}).click();await phone.getByText('已暂停 · 暂存保留',{exact:true}).waitFor();await phone.getByRole('button',{name:'继续',exact:true}).click();
 await desk.getByRole('button',{name:'配对设备',exact:true}).click();await desk.getByRole('button',{name:'下一步'}).click();await desk.getByText('DEMO · 126').waitFor();await desk.getByRole('button',{name:'下一步'}).click();await desk.getByRole('button',{name:'返回设备'}).click();await desk.getByRole('heading',{name:'设备',exact:true}).waitFor();
 await desk.getByRole('button',{name:'管理',exact:true}).click();await desk.getByRole('button',{name:'撤销授权示例'}).click();await phone.getByText('无法访问文件').waitFor();
 for(const s of ['offline','empty','loading','failed','normal']){await page.locator('#scenario').selectOption(s);assert.equal(await page.locator('#scenario').inputValue(),s)}
 await page.locator('#scenario').selectOption('failed');await desk.getByRole('button',{name:'重试',exact:true}).click();assert.equal(await page.locator('#scenario').inputValue(),'normal');
 await page.locator('#theme').click();assert.equal(await page.locator('html').getAttribute('data-theme'),'dark');await page.screenshot({path:'/tmp/m4-dark.png',fullPage:true});
 await page.setViewportSize({width:390,height:844});assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=390),true);assert.deepEqual(errors,[]);
 console.log('PASS paired desktop/mobile navigation, search/preview/download, pause/resume, 3-step pairing, revoke, six states, retry, theme and 390px no horizontal overflow; no page errors');
 await browser.close();
})().catch(e=>{console.error(e);process.exit(1)});
