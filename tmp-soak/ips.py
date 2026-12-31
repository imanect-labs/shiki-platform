"""クラッシュの記録から、落ちたスレッドの呼び出しを出す（一時的なもの）。"""
import glob, json, os
for f in sorted(glob.glob(os.path.expanduser("~/Library/Logs/DiagnosticReports/*hiki*.ips")), key=os.path.getmtime)[-2:]:
    text = open(f).read(); body = json.loads(text[text.index("\n"):])
    print("####", f, body.get("exception"), body.get("faultingThread"), body.get("procLaunch"), body.get("captureTime"))
    images = body["usedImages"]
    for i, t in enumerate(body["threads"]):
        if i != body.get("faultingThread") and i != 0: continue
        print("thread", i, t.get("name"), t.get("queue"))
        for fr in t["frames"][:45]:
            im = images[fr["imageIndex"]]
            print("   ", im.get("name"), fr.get("symbol"), "+", fr.get("symbolLocation"), hex(fr["imageOffset"]), fr.get("sourceFile", ""), fr.get("sourceLine", ""))
