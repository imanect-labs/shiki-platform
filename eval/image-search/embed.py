"""usage: emb.py eg2 <tokens> | clip   （CPU・float32）"""

import sys, json, time, resource, numpy as np, torch
from PIL import Image, ImageOps

torch.set_num_threads(4)
S = "set/"
man = json.load(open("data/manifest.json"))
qs = json.load(open("data/queries.json"))
n = int(sys.argv[3]) if len(sys.argv) > 3 else len(man)


def op(m):
    im = ImageOps.exif_transpose(Image.open(S + "images/" + m["file"])).convert("RGBA")
    b = Image.new("RGBA", im.size, "white")
    b.alpha_composite(im)
    return b.convert("RGB")


t0 = time.time()
if sys.argv[1] == "eg2":
    from sentence_transformers import SentenceTransformer

    m = SentenceTransformer(
        "google/embeddinggemma-2",
        device="cpu",
        model_kwargs={"dtype": torch.float32},
        config_kwargs={"audio_config": None},
    )
    k = int(sys.argv[2])
    ip = (
        m.tokenizer.image_processor
        if hasattr(m.tokenizer, "image_processor")
        else m[0].processor.image_processor
    )
    print("before", ip.max_soft_tokens if hasattr(ip, "max_soft_tokens") else ip)
    ip.max_soft_tokens = k
    fi = lambda im: m.encode([im], normalize_embeddings=True, show_progress_bar=False)[
        0
    ]
    ft = lambda q: m.encode(
        [q],
        prompt_name="SearchQuery",
        normalize_embeddings=True,
        show_progress_bar=False,
    )[0]
    tag = f"eg2_{k}"
else:
    from transformers import AutoImageProcessor, AutoModel, AutoTokenizer

    H = "line-corporation/clip-japanese-base"
    tk = AutoTokenizer.from_pretrained(H, trust_remote_code=True)
    pr = AutoImageProcessor.from_pretrained(H, trust_remote_code=True)
    m = AutoModel.from_pretrained(H, trust_remote_code=True)
    nz = lambda v: (v / v.norm(dim=-1, keepdim=True))[0].numpy()

    @torch.no_grad()
    def fi(im):
        return nz(m.get_image_features(**pr(im, return_tensors="pt")))

    @torch.no_grad()
    def ft(q):
        return nz(m.get_text_features(**tk([q])))

    tag = "clip"
load = time.time() - t0
ti = []
I = []
for j, x in enumerate(man[:n]):
    im = op(x)
    a = time.time()
    I.append(fi(im))
    ti.append(time.time() - a)
tq = []
T = []
for q in qs:
    a = time.time()
    T.append(ft(q["query"]))
    tq.append(time.time() - a)
if n == len(man):
    np.savez(f"set/emb_{tag}.npz", I=np.stack(I), T=np.stack(T))
print(
    json.dumps(
        dict(
            tag=tag,
            dim=len(I[0]),
            params=sum(p.numel() for p in m.parameters()),
            load_s=round(load, 1),
            img_med_s=round(float(np.median(ti)), 3),
            img_per_s=round(len(ti) / sum(ti), 2),
            q_med_ms=round(1000 * float(np.median(tq)), 1),
            rss_gb=round(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1e6, 2),
            nan=bool(np.isnan(np.stack(I)).any()),
        )
    )
)
