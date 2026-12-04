"""Build the VR keyboard's suggestion word list.

    python tools/make-wordlist.py path/to/main_en_US__experimental.combined

Source: HeliBoard's aosp-dictionaries,
https://codeberg.org/Helium314/aosp-dictionaries (wordlists/), built from
the Leipzig Corpora Collection; the source lists are under CC BY 4.0
(https://creativecommons.org/licenses/by/4.0/). We keep the 50,000 most
frequent words, drop those it marks possibly offensive or not a word, and
write `word<TAB>frequency` (0-255), most frequent first.
"""
import os
import sys

KEEP = 50_000
OUT = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                   "crates", "rsoverlay-ui", "assets", "words", "en-US.txt")


def main(src):
    words = {}
    for line in open(src, encoding="utf-8"):
        if not line.startswith(" word="):
            continue
        fields = dict(p.split("=", 1) for p in line.strip().split(",") if "=" in p)
        w = fields.get("word", "")
        if not w or fields.get("possibly_offensive") == "true" or fields.get("not_a_word") == "true":
            continue
        # Typed one letter at a time: skip what the keys can't type easily.
        if any(c.isspace() for c in w) or len(w) > 24:
            continue
        f = int(fields.get("f", "0"))
        words[w] = max(f, words.get(w, 0))
    # One entry per word: "In" (sentence start) folds into "in"; names
    # with no lowercase form ("English", "I") keep their spelling.
    folded = {}
    for w, n in words.items():
        k = w.lower()
        spell, f0 = folded.get(k, (w, 0))
        if w == k or (spell != k and n > f0):
            spell = w
        folded[k] = (spell, max(n, f0))
    top = sorted(folded.values(), key=lambda kv: (-kv[1], kv[0]))[:KEEP]
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w", encoding="utf-8", newline="\n") as f:
        f.write("# Word suggestions, en-US: the 50,000 most frequent words, most frequent first.\n")
        f.write("# From HeliBoard's aosp-dictionaries (Leipzig Corpora Collection),\n")
        f.write("# https://codeberg.org/Helium314/aosp-dictionaries, under CC BY 4.0:\n")
        f.write("# https://creativecommons.org/licenses/by/4.0/ . Built by tools/make-wordlist.py;\n")
        f.write("# words marked possibly offensive were removed.\n")
        for w, n in top:
            f.write(f"{w}\t{n}\n")
    print(OUT, len(top), "words")


if __name__ == "__main__":
    main(sys.argv[1])
