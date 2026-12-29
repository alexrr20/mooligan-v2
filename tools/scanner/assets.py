"""Install the pinned evaluation data. Only main() needs a network connection."""

import csv
import hashlib
import os
import subprocess
from pathlib import Path

from collector_vision import CatalogV2

ROOT = Path(__file__).resolve().parents[2]
DATA = Path(os.environ.get("SCANNER_DATA", ROOT / "data/scanner")).expanduser().resolve()
FRAMES = DATA / "solring"
DATASET = "11f4c7ba2201dfc67df88093ed49ca8013f23b14"
FEED = "d94c6ee0a193c1106ff31d5988f3f7c1bceadc62"
INDEX = 124
CSV_HASH = "6ede659cb007c9895578c3c91888f916b20593da1607b5bdfab5205bb7e9f08d"
IMAGE_HASH = "fcb706ff7afd3b9adb403eba0cd23b8bbebb72086e13f23538f2027c67b937bd"


def read_frames():
    manifest = FRAMES / "corners.csv"
    if hashlib.sha256(manifest.read_bytes()).hexdigest() != CSV_HASH:
        raise ValueError(f"Unexpected benchmark metadata in {manifest}")
    with manifest.open(newline="") as file:
        rows = list(csv.DictReader(file))
    digest = hashlib.sha256()
    missing = []
    for row in rows:
        path = FRAMES / row["img_path"]
        if path.is_file():
            digest.update(path.read_bytes())
        else:
            missing.append(row["img_path"])
    if missing:
        raise FileNotFoundError(f"{len(missing)} missing benchmark images: {missing}")
    if digest.hexdigest() != IMAGE_HASH:
        raise ValueError("Unexpected frame contents. Check the dataset revision and Git LFS.")
    return rows


def load_index(*, prepare=False):
    options = {}
    if prepare:
        options["feed_url"] = (
            f"https://raw.githubusercontent.com/HanClinto/CollectorVisionCatalog/{FEED}/catalog-feed-v2.json"
        )
    return CatalogV2.load(
        "mtg", version=INDEX, cache_dir=DATA / "index", offline=not prepare, **options
    )


def main():
    DATA.mkdir(parents=True, exist_ok=True)
    if not FRAMES.exists():
        subprocess.run(
            [
                "git",
                "clone",
                "--revision",
                DATASET,
                "https://huggingface.co/datasets/HanClinto/solring-eval",
                FRAMES,
            ],
            check=True,
        )
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=FRAMES, text=True)
    if revision.strip() != DATASET:
        raise ValueError(f"Expected {DATASET} in {FRAMES}. Use a fresh SCANNER_DATA directory.")
    if not (FRAMES / "corners.csv").exists():
        subprocess.run(["git", "checkout", "--detach", DATASET], cwd=FRAMES, check=True)
    subprocess.run(["git", "lfs", "install", "--local"], cwd=FRAMES, check=True)
    subprocess.run(["git", "lfs", "pull"], cwd=FRAMES, check=True)
    print(f"Verified {len(read_frames())} frames")
    print(f"Installed {len(load_index(prepare=True).records)} reference faces in {DATA}")


if __name__ == "__main__":
    main()
