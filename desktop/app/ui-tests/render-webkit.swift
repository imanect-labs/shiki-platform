// 全部の状態を、macOS のアプリと同じ WebKit で描き、調べて、撮る。窓は作らず、前面にも出ない。
//
//   swift desktop/app/ui-tests/render-webkit.swift <画像の出力先>
//
// ファイルはアプリと同じ CSP を付けて、このスクリプトが返す。ネットワークには出ない。
import AppKit
import WebKit

let tests = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
let app = tests.deletingLastPathComponent()
let ui = app.appendingPathComponent("ui").standardizedFileURL

guard CommandLine.arguments.count == 2 else { fatalError("出力先を 1 つ渡す") }
let out = URL(fileURLWithPath: CommandLine.arguments[1])
try FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)

let config = try JSONSerialization.jsonObject(with: Data(contentsOf: app.appendingPathComponent("tauri.conf.json")))
let csp = (((config as! [String: Any])["app"] as! [String: Any])["security"] as! [String: Any])["csp"] as! String
let inspect = try String(contentsOf: tests.appendingPathComponent("inspect.mjs"), encoding: .utf8)
    .replacingOccurrences(of: "export function", with: "function")

final class Files: NSObject, WKURLSchemeHandler {
    func webView(_ webView: WKWebView, start task: WKURLSchemeTask) {
        let url = task.request.url!
        let target = ui.appendingPathComponent(url.path).standardizedFileURL
        guard url.host == "localhost", target.path.hasPrefix(ui.path), let body = try? Data(contentsOf: target) else {
            task.didFailWithError(URLError(.fileDoesNotExist))
            return
        }
        let types = ["html": "text/html", "js": "text/javascript", "css": "text/css", "svg": "image/svg+xml"]
        let headers = [
            "Content-Type": "\(types[target.pathExtension] ?? "application/octet-stream"); charset=utf-8",
            "Content-Security-Policy": csp,
        ]
        task.didReceive(HTTPURLResponse(url: url, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: headers)!)
        task.didReceive(body)
        task.didFinish()
    }

    func webView(_ webView: WKWebView, stop task: WKURLSchemeTask) {}
}

/// `done` が真になるまで、イベントを回して待つ。
func wait(_ what: String, _ done: () -> Bool) {
    let limit = Date().addingTimeInterval(20)
    while !done() {
        if Date() > limit { fatalError("待ち切れない: \(what)") }
        RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
    }
}

func evaluate(_ view: WKWebView, _ script: String) -> Any? {
    var result: Any?
    var finished = false
    view.callAsyncJavaScript(script, arguments: [:], in: nil, in: .page) { reply in
        switch reply {
        case .success(let value): result = value
        case .failure(let error): fatalError("JavaScript: \(error)")
        }
        finished = true
    }
    wait("JavaScript") { finished }
    return result
}

func snapshot(_ view: WKWebView, _ name: String) {
    var image: NSImage?
    let configuration = WKSnapshotConfiguration()
    configuration.afterScreenUpdates = false
    view.takeSnapshot(with: configuration) { result, error in
        if let error { fatalError("撮れない: \(error)") }
        image = result
    }
    wait("撮影 \(name)") { image != nil }
    let bitmap = NSBitmapImageRep(data: image!.tiffRepresentation!)!
    try! bitmap.representation(using: .png, properties: [:])!.write(to: out.appendingPathComponent("\(name).png"))
}

NSApplication.shared.setActivationPolicy(.prohibited)

let sizes: [(String, CGSize)] = [
    ("wide", CGSize(width: 1280, height: 860)),
    ("setup", CGSize(width: 520, height: 460)),
    ("min", CGSize(width: 400, height: 420)),
]
var problems: [String] = []
var lowest = 21.0
var states: [String] = []

for theme in ["light", "dark"] {
    for (size, dimensions) in sizes {
        let configuration = WKWebViewConfiguration()
        configuration.setURLSchemeHandler(Files(), forURLScheme: "uitest")
        configuration.websiteDataStore = .nonPersistent()
        configuration.userContentController.addUserScript(WKUserScript(
            source: """
                window.problems = [];
                addEventListener("error", (e) => problems.push(String(e.message)));
                document.addEventListener("securitypolicyviolation", (e) => problems.push("CSP " + e.violatedDirective));
                """,
            injectionTime: .atDocumentStart, forMainFrameOnly: true))
        let view = WKWebView(frame: CGRect(origin: .zero, size: dimensions), configuration: configuration)
        view.appearance = NSAppearance(named: theme == "dark" ? .darkAqua : .aqua)

        func open(_ path: String, until ready: String) {
            view.load(URLRequest(url: URL(string: "uitest://localhost/screens/\(path)")!))
            RunLoop.current.run(until: Date().addingTimeInterval(0.05))
            wait(path) { !view.isLoading }
            var found = false
            wait(path) {
                found = evaluate(view, "return !!document.querySelector('\(ready)')") as? Bool ?? false
                return found
            }
        }

        if states.isEmpty {
            open("dev.html", until: ".index a")
            states = evaluate(view, "return [...document.querySelectorAll('.index a')].map(a => a.href.split('=')[1])")
                as! [String]
        }

        var statusBox: String?
        for state in states {
            open("preview.html?state=\(state)", until: "h1")
            _ = evaluate(view, """
                document.getAnimations().forEach((a) => a.effect.getTiming().iterations === 1 && a.finish());
                await new Promise((done) => setTimeout(done, 40));
                """)
            let report = evaluate(view, "\(inspect)\nreturn inspect();") as! [String: Any]
            lowest = min(lowest, (report["lowest"] as! NSNumber).doubleValue)
            let found = (report["found"] as! [String]) + (evaluate(view, "return window.problems") as! [String])
            problems += found.map { "\(state) \(size) \(theme): \($0)" }
            if let box = evaluate(view, """
                const box = document.querySelector(".status");
                if (!box || !document.querySelector(".status .kind")) return null;
                const r = box.getBoundingClientRect();
                return [r.x, r.y, r.width, r.height].join(",");
                """) as? String {
                if statusBox == nil { statusBox = box }
                if statusBox != box { problems.append("\(state) \(size) \(theme): 状態の枠が動く \(box)") }
            }
            let name = "webkit-\(theme)-\(size)-\(state)"
            snapshot(view, name)
            let overflow = evaluate(view, "return document.documentElement.scrollHeight - innerHeight") as! NSNumber
            if overflow.intValue > 0 {
                _ = evaluate(view, """
                    scrollTo(0, document.documentElement.scrollHeight);
                    await new Promise((done) => setTimeout(done, 60));
                    """)
                snapshot(view, "\(name)-bottom")
            }
        }
    }
}

print("状態 \(states.count)、一番低いコントラスト \(String(format: "%.2f", lowest))")
if !problems.isEmpty {
    print(problems.joined(separator: "\n"))
    exit(1)
}
print("OK")
