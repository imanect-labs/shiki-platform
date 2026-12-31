"""画像の埋め込みを別のプロセスで流しながら、文書の検索の問い（Ruri）がどれだけ遅れるかを測る。

使い方:
    python contention.py --image-threads 2 --image-prefix "nice -n 19"     # CPU どうし
    python contention.py --image-device cuda --text-device cuda            # 同じ GPU を分け合う
    python contention.py --image-device cuda --text-device cpu             # 画像だけ GPU

「問いだけ」「画像だけ」「両方」を --seconds 秒ずつ測る。
問いは --interval 秒ごとに届くものとし、前の問いが終わっていなければ待たせる。
画像は決まった数枚を同じ順で繰り返す。場面ごとにプロセスを作り直し、準備の 1 枚のあと、先頭から始める。
"""

import argparse
import itertools
import shlex
import subprocess
import sys
import threading
import time

import numpy as np
import torch

from common import RURI, RURI_REVISION, dtype_for, load_gemma, load_manifest, open_image

READY = "ready"
IMAGE_COUNT = 6


def run_images(device: str, threads: int, tokens: int) -> None:
    """画像を 1 枚ずつ、止められるまで埋め込みにする。1 枚終わるごとに時刻を出す。"""
    torch.set_num_threads(threads)
    model = load_gemma(device, tokens)
    manifest = load_manifest()
    # 種類ごとに並んだ一覧から等間隔に取り、写真・イラスト・図を混ぜる。
    files = [entry["file"] for entry in manifest[:: len(manifest) // IMAGE_COUNT][:IMAGE_COUNT]]
    model.encode([open_image(files[0])], show_progress_bar=False)
    print(READY, flush=True)
    for file in itertools.cycle(files):
        model.encode([open_image(file)], show_progress_bar=False)
        print(time.time(), flush=True)


class ImageProcess:
    """画像を流す別プロセス。終わった時刻を読み続け、区間ごとの枚/秒を出す。"""

    def __init__(self, args):
        command = [
            *shlex.split(args.image_prefix),
            *(sys.executable, __file__, "--worker"),
            *("--image-device", args.image_device),
            *("--image-threads", str(args.image_threads)),
            *("--tokens", str(args.tokens)),
        ]
        self.finished: list[float] = []
        self.process = subprocess.Popen(command, stdout=subprocess.PIPE, text=True)
        for line in self.process.stdout:
            if line.strip() == READY:
                break
        else:
            sys.exit(f"画像のプロセスが始まらなかった（終了コード {self.process.wait()}）")
        threading.Thread(target=self._read, daemon=True).start()

    def __enter__(self):
        return self

    def __exit__(self, *_) -> None:
        self.process.terminate()
        self.process.wait()

    def _read(self) -> None:
        for line in self.process.stdout:
            self.finished.append(float(line))

    def rate(self, start: float, end: float) -> str:
        if self.process.poll() is not None:
            sys.exit(
                f"測っている間に画像のプロセスが止まった（終了コード {self.process.returncode}）"
            )
        count = sum(start <= moment <= end for moment in self.finished)
        return f"画像 {count / (end - start):.2f} 枚/秒（{count} 枚）"


def measure_queries(model, seconds: float, interval: float) -> str:
    """計算の時間と、届いてから答えが出るまでの時間（待ちを含む）を分けて出す。"""
    model.encode(["検索クエリ: 段ボール"])
    computed, answered = [], []
    begin = time.perf_counter()
    for number in range(int(seconds / interval)):
        arrival = begin + number * interval
        time.sleep(max(0.0, arrival - time.perf_counter()))
        start = time.perf_counter()
        if start - begin >= seconds:
            break
        model.encode(["検索クエリ: 倉庫の写真"])
        end = time.perf_counter()
        computed.append(1000 * (end - start))
        answered.append(1000 * (end - arrival))
    texts = [
        f"{name} {np.median(values):.1f} / {np.quantile(values, 0.95):.1f} ms"
        for name, values in (("計算", computed), ("待ちを含む", answered))
    ]
    return f"問い（中央値 / p95）{'・'.join(texts)}（届いた {int(seconds / interval)} 件のうち {len(computed)} 件を処理）"


def main() -> None:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawTextHelpFormatter
    )
    parser.add_argument("--image-device", default="cpu", choices=["cpu", "cuda"])
    parser.add_argument("--text-device", default="cpu", choices=["cpu", "cuda"])
    parser.add_argument("--image-threads", type=int, default=2, help="画像の側の CPU のスレッド数")
    parser.add_argument("--text-threads", type=int, default=4, help="文書の側の CPU のスレッド数")
    parser.add_argument(
        "--image-prefix",
        default="",
        help='画像の側の前に付けるコマンド（"nice -n 19"・"taskset -c 0,1" など）',
    )
    parser.add_argument("--tokens", type=int, default=70, choices=[70, 140, 280])
    parser.add_argument("--seconds", type=float, default=30, help="1 つの場面を測る秒数")
    parser.add_argument("--interval", type=float, default=0.25, help="問いが届く間隔（秒）")
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.interval <= 0:
        parser.error("--interval は 0 より大きくする")
    if args.worker:
        run_images(args.image_device, args.image_threads, args.tokens)
        return

    from sentence_transformers import SentenceTransformer

    torch.set_num_threads(args.text_threads)
    model = SentenceTransformer(
        RURI,
        revision=RURI_REVISION,
        device=args.text_device,
        model_kwargs={"dtype": dtype_for(args.text_device)},
    )
    print("問いだけ:", measure_queries(model, args.seconds, args.interval), flush=True)
    with ImageProcess(args) as images:
        start = time.time()
        time.sleep(args.seconds)
        print("画像だけ:", images.rate(start, time.time()), flush=True)
    with ImageProcess(args) as images:
        start = time.time()
        queries = measure_queries(model, args.seconds, args.interval)
        print("両方:", f"{queries}、{images.rate(start, time.time())}", flush=True)


if __name__ == "__main__":
    main()
