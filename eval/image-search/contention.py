"""画像の埋め込みを別のプロセスで流しながら、文書の検索の問い（Ruri）がどれだけ遅れるかを測る。

使い方:
    python contention.py --image-threads 2 --image-prefix "nice -n 19"     # CPU どうし
    python contention.py --image-device cuda --text-device cuda            # 同じ GPU を分け合う
    python contention.py --image-device cuda --text-device cpu             # 画像だけ GPU

「問いだけ」「画像だけ」「両方」を --seconds 秒ずつ測る。
問いは --interval 秒ごとに届くものとし、前の問いが終わっていなければ待たせる。
画像は種類ごとに 2 枚、計 6 枚を同じ順で繰り返す。場面ごとにプロセスを作り直す。
両方の準備が済んでから開始の時刻を決めて同時に始め、同じ締切までに終わった件数だけを数える。
"""

import argparse
import itertools
import shlex
import subprocess
import sys
import time
from fractions import Fraction

import numpy as np
import torch

from common import RURI, RURI_REVISION, dtype_for, load_gemma, load_manifest, open_image

READY = "ready"
PER_KIND = 2
# 両方の側が開始の時刻を受け取ってから始まるまでの余裕（秒）。
LEAD = 0.5
# 締切のあと、計算の途中の 1 枚が終わるのを待つ上限（秒）。
GRACE = 60.0


def sample_files() -> list[str]:
    """写真・イラスト・図から、一覧の中ほどの PER_KIND 枚ずつを、種類が交互になる順で返す。"""
    groups = []
    for kind in ("photo", "illustration", "diagram"):
        files = [entry["file"] for entry in load_manifest() if entry["kind"] == kind]
        groups.append([files[len(files) * n // (PER_KIND + 1)] for n in range(1, PER_KIND + 1)])
    return [file for group in zip(*groups, strict=True) for file in group]


def wait_until(moment: float) -> None:
    time.sleep(max(0.0, moment - time.monotonic()))


def run_images(device: str, threads: int, tokens: int) -> None:
    """画像を 1 枚ずつ、締切まで埋め込みにする。最後に、締切までに終わった枚数を出す。

    開始と締切の時刻は、標準入力の 1 行で受け取る。時刻は time.monotonic()。Linux では、別のプロセスとも同じ時計になる。
    """
    torch.set_num_threads(threads)
    model = load_gemma(device, tokens)
    files = sample_files()
    model.encode([open_image(files[0])], show_progress_bar=False)
    print(READY, flush=True)
    begin, deadline = map(float, sys.stdin.readline().split())
    wait_until(begin)
    count = 0
    for file in itertools.cycle(files):
        if time.monotonic() >= deadline:
            break
        model.encode([open_image(file)], show_progress_bar=False)
        count += time.monotonic() <= deadline
    print(count, flush=True)


class ImageProcess:
    """画像を流す別プロセス。枚数は子が数え、最後に 1 度だけ受け取る。"""

    def __init__(self, args):
        command = [
            *shlex.split(args.image_prefix),
            *(sys.executable, __file__, "--worker"),
            *("--image-device", args.image_device),
            *("--image-threads", str(args.image_threads)),
            *("--tokens", str(args.tokens)),
        ]
        self.process = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
        )
        for line in self.process.stdout:
            if line.strip() == READY:
                break
        else:
            sys.exit(f"画像のプロセスが始まらなかった（終了コード {self.process.wait()}）")

    def __enter__(self):
        return self

    def __exit__(self, *_) -> None:
        self.process.kill()
        self.process.wait()

    def start(self, begin: float, deadline: float) -> None:
        self.deadline = deadline
        self.process.stdin.write(f"{begin!r} {deadline!r}\n")
        self.process.stdin.flush()

    def result(self, seconds: float) -> str:
        """子が数え終わるのを待ち、締切までに終わった枚数と枚/秒を返す。"""
        limit = max(0.0, self.deadline + GRACE - time.monotonic())
        try:
            output, _ = self.process.communicate(timeout=limit)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            sys.exit(
                f"測定に失敗した: 画像のプロセスが、締切から {GRACE:.0f} 秒たっても終わらなかった"
            )
        if self.process.returncode != 0:
            sys.exit(f"画像のプロセスが途中で止まった（終了コード {self.process.returncode}）")
        return f"画像 {int(output) / seconds:.2f} 枚/秒（{int(output)} 枚）"


def arrival_times(seconds: float, interval: float) -> list[float]:
    """始めてから何秒後に問いが届くか。締切より前に届くものを、すべて入れる。

    0.9 秒を 0.3 秒ごとに分けるような場合に小数の丸めで 1 件増えないよう、書かれたとおりの値で比べる。
    """
    step, end = Fraction(str(interval)), Fraction(str(seconds))
    times = (number * step for number in itertools.count())
    return [float(moment) for moment in itertools.takewhile(lambda moment: moment < end, times)]


def measure_queries(model, begin: float, seconds: float, interval: float) -> str:
    """締切までに答えた問いの、計算の時間と、届いてからの時間（待ちを含む）を出す。"""
    computed, answered = [], []
    arrivals = arrival_times(seconds, interval)
    for offset in arrivals:
        arrival = begin + offset
        wait_until(arrival)
        start = time.monotonic()
        if start >= begin + seconds:
            break
        model.encode(["検索クエリ: 倉庫の写真"])
        end = time.monotonic()
        if end > begin + seconds:
            break
        computed.append(1000 * (end - start))
        answered.append(1000 * (end - arrival))
    wait_until(begin + seconds)
    if not computed:
        return f"問い（届いた {len(arrivals)} 件のうち 0 件に締切までに答えた）"
    texts = [
        f"{name} {np.median(values):.1f} / {np.quantile(values, 0.95):.1f} ms"
        for name, values in (("計算", computed), ("待ちを含む", answered))
    ]
    return f"問い（中央値 / p95）{'・'.join(texts)}（届いた {len(arrivals)} 件のうち {len(computed)} 件に締切までに答えた）"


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
    warm_up = ["検索クエリ: 段ボール"]
    model.encode(warm_up)
    begin = time.monotonic() + LEAD
    print("問いだけ:", measure_queries(model, begin, args.seconds, args.interval), flush=True)
    with ImageProcess(args) as images:
        begin = time.monotonic() + LEAD
        images.start(begin, begin + args.seconds)
        print("画像だけ:", images.result(args.seconds), flush=True)
    with ImageProcess(args) as images:
        model.encode(warm_up)
        begin = time.monotonic() + LEAD
        images.start(begin, begin + args.seconds)
        queries = measure_queries(model, begin, args.seconds, args.interval)
        print("両方:", f"{queries}、{images.result(args.seconds)}", flush=True)


if __name__ == "__main__":
    main()
