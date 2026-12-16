"""Run with Vite on port 1420. Desktop commands are stubbed in Chromium."""

import json
from pathlib import Path
import os
import shutil
from playwright.sync_api import sync_playwright

with sync_playwright() as p:
    b = p.chromium.launch(
        executable_path=os.getenv("CHROMIUM") or shutil.which("chromium"), headless=True
    )
    page = b.new_page()
    page.set_default_timeout(8000)
    errors = []
    page.on("pageerror", lambda x: errors.append(str(x)))
    for w, h in [(540, 660), (480, 540), (900, 900)]:
        page.set_viewport_size({"width": w, "height": h})
        page.goto("http://localhost:1420/?window=settings")
        page.wait_for_selector("button")
        page.mouse.move(225, 330)
        page.mouse.wheel(0, 3000)
        page.wait_for_timeout(350)
        print(
            w,
            h,
            page.evaluate(
                """() => {let a=document.querySelector('.opendive-scroll'),s=[...document.querySelectorAll('button')].at(-1);return [a.clientHeight,a.scrollHeight,a.scrollTop,s.innerText,s.getBoundingClientRect().top]}"""
            ),
        )
        assert page.locator("button").last.bounding_box()["y"] < h - 25
        assert page.locator(".opendive-scroll").first.evaluate(
            "(e)=>e.scrollHeight<=e.clientHeight || e.scrollTop>0"
        )
        page.get_by_text("English", exact=True).click()
        page.get_by_text("Ollama", exact=True).click()
        assert page.get_by_text("qwen2.5vl:7b", exact=True).count() == 1
        assert page.get_by_text("Save", exact=True).count() == 1
    page.set_viewport_size({"width": 380, "height": 236})
    page.add_init_script("""window.calls=[]; window.handlers={};window.fire=(name,payload)=>handlers[name]({payload});
 window.__TAURI_EVENT_PLUGIN_INTERNALS__={unregisterListener(){}};
 window.__TAURI_INTERNALS__={transformCallback:f=>f,invoke:async(cmd,a)=>{
 if(cmd==='plugin:event|listen'){handlers[a.event]=a.handler;return 1}
 if(cmd==='get_settings')throw Error('use defaults');
 if(cmd==='list_gemini_models'){calls.push(cmd);return ['gemini-from-api']}
 if(cmd==='diagnostics'||cmd==='learning_summary')return [];
 if(cmd==='mcp_session')return a.enabled?{url:"http://127.0.0.1:12121/mcp",token:"private-secret"}:null;
 if(cmd==='save_settings_cmd'){window.saved=a.settings;throw Error("stubbed save")}
 if(cmd==='resolve_confirmation'){
    window.sent=(window.sent||0)+1;
    if(sent===1)throw Error('temporary transport failure');
    window.confirmed=a;
    return new Promise(resolve=>window.accept=resolve);
 }
 if(cmd==='resolve_mcp'){window.resolved=a;return true}
 if(cmd==='get_agent_snapshot')return {active:true,status:'thinking',detail:'Test'};
 if(cmd==='transcribe_audio')return new Promise(r=>window.finishSTT=r);
 calls.push(cmd); }};
 window.SpeechRecognition=window.webkitSpeechRecognition=class {start(){window.testSpeech=this} stop(){this.onend()}};
 """)
    page.set_viewport_size({"width": 540, "height": 660})
    page.goto("http://localhost:1420/?window=settings")
    page.get_by_text("English", exact=True).click()
    page.wait_for_function('!!handlers["settings:updated"]')
    page.evaluate("""fire("settings:updated",{configured_providers:{gemini:true},masked_keys:{gemini:"***"},model_speed:"balanced",mode:"autonomous",mouse_speed:"fast",voice_reply_enabled:false,hands_free_steering:false,tts_voice:"auto",confirm_sensitive_actions:true})""")
    assert page.evaluate("!calls.includes('list_gemini_models')")
    page.get_by_text("List models from API", exact=True).click()
    page.get_by_label("Gemini models").select_option("gemini-from-api")
    assert page.locator('input[value="gemini-from-api"]').count() == 1
    print("On-demand Gemini discovery and selection OK")
    page.get_by_text("ChatGPT", exact=True).click()
    assert not page.locator("input[type=password]").count()
    page.get_by_text("Check sign-in", exact=True).click()
    page.get_by_text("Signed in with ChatGPT.", exact=True).wait_for()
    page.locator('select:has(option[value=fastest])').select_option("fastest")
    page.get_by_placeholder("Local rules only").fill("gpt-test-fast")
    page.get_by_text("Enable for session").click()
    page.get_by_text("http://127.0.0.1:12121/mcp", exact=True).wait_for()
    assert "private-secret" not in page.locator("body").inner_text()
    page.get_by_text("Disconnect", exact=True).click()
    page.get_by_text("Enable for session").wait_for()
    page.get_by_text("Save", exact=True).click()
    page.wait_for_function("window.saved !== undefined")
    assert page.evaluate('saved.active_provider==="chatgpt" && saved.voice_engine==="text" && saved.models["chatgpt.fast"]==="gpt-test-fast"')
    print("ChatGPT settings, quick model and MCP controls OK")
    page.set_viewport_size({"width": 380, "height": 356})
    page.goto("http://localhost:1420/?window=command")
    page.wait_for_selector("button")
    if "-" in json.loads(Path("package.json").read_text())["version"]:
        page.get_by_test_id("test-version").wait_for()
    page.wait_for_function('!!handlers["agent:confirmation-required"] && !!handlers["mcp:closed"]')
    page.evaluate("""fire("agent:confirmation-required",{id:11,run_id:0,reasons:["MCP request"],actions:[],window_title:"",overlay_text:"Review this task"})""")
    page.get_by_text("Review this task",exact=True).wait_for()
    page.evaluate('fire("mcp:closed",12)')
    page.get_by_text("Review this task",exact=True).wait_for()
    page.locator("button").last.click()
    page.wait_for_function("window.resolved !== undefined")
    assert page.evaluate('resolved.id===11 && resolved.approved===true')
    page.evaluate(
        """fire("agent:confirmation-required",{id:4,run_id:1,reasons:["General reason","Second reason"],actions:[{type:"type_text",text:"Test output"}],window_title:"Test title",target_control:"Next page",overlay_text:"Plan"})"""
    )
    page.wait_for_timeout(200)
    print("confirm", page.locator("body").inner_text())
    assert "Second reason" in page.locator("body").inner_text()
    assert "Next page" in page.locator("body").inner_text()
    assert "Test output" not in page.locator("body").inner_text()
    assert "type_text" not in page.locator("body").inner_text()
    page.evaluate("""fire("agent:confirmation-required",{id:5,run_id:2,reasons:["A system command could change files or settings."],actions:[{type:"run_shell",command:"powershell sensitive"}],window_title:"Paint",target_control:"powershell -Command private",overlay_text:"raw model output"})""")
    page.get_by_text("A system command could change files or settings.",exact=True).wait_for()
    body=page.locator("body").inner_text()
    assert all(s not in body for s in ["powershell", "run_shell", "raw model output", "{"])
    page.get_by_text("Onayla",exact=True).click()
    page.get_by_text("Onay iletilemedi.",exact=False).wait_for()
    button=page.get_by_text("Onayla",exact=True)
    button.click()
    button.click()
    assert page.evaluate("sent===2 && confirmed.id===5 && confirmed.approved")
    page.evaluate('accept(true)')
    button.wait_for(state="hidden")
    print("Failed approval can be retried and double click sends once")
    page.evaluate('fire("agent:confirmation-cleared",{})')
    page.evaluate("""fire("agent:reply",{text:JSON.stringify({type:"click",x:385,y:985}),speak:true});
        fire("agent:error",{message:"powershell -Command sensitive"})""")
    page.get_by_text("İşlem tamamlanamadı. Lütfen tekrar deneyin.",exact=True).wait_for()
    assert "powershell" not in page.locator("body").inner_text()
    assert page.evaluate("!calls.includes('synthesize_speech')")
    page.evaluate('fire("agent:confirmation-required",{id:6,run_id:2,reasons:["Review"],actions:[]})')
    page.evaluate('fire("agent:confirmation-cleared",{})')
    page.locator("div[role=button]").click()
    page.wait_for_function("window.testSpeech !== undefined")
    page.evaluate('testSpeech.onresult({results:[[{transcript:"test"}]]})')
    page.locator("button").first.click()
    page.wait_for_timeout(2500)
    print("post-stop", page.evaluate("calls"))
    assert "emergency_stop" in page.evaluate("calls")
    assert "submit_prompt" not in page.evaluate("calls")
    page.locator("div[role=button]").click(modifiers=["Shift"])
    page.get_by_label("Command").fill("Hello")
    page.keyboard.press("Enter")
    page.wait_for_function('calls.includes("submit_prompt")')
    page.evaluate("""window.testSpeech = null;
 fire("settings:updated",{language:"en",voice_engine:"text",configured_providers:{gemini:true},voice_reply_enabled:true,hands_free_steering:true});
 """)
    page.wait_for_timeout(150)
    page.locator("div[role=button]").click()
    page.get_by_label("Command").wait_for()
    page.evaluate('fire("agent:reply",{speak:true,text:"Silent"})')
    page.wait_for_timeout(150)
    assert page.evaluate("testSpeech === null && !calls.includes('synthesize_speech')")
    print("Text-only mode OK")
    page.goto("http://localhost:1420/?window=overlay")
    page.wait_for_function('!!handlers["overlay:render"]')
    page.evaluate(
        'fire("overlay:render",{mode:"guide",annotations:[],overlay_text:"Test overlay"})'
    )
    page.wait_for_selector("text=Test overlay")
    page.evaluate('fire("overlay:clear",{})')
    page.wait_for_selector("text=Test overlay", state="detached")
    print("overlay OK")
    assert not errors, errors
    b.close()
