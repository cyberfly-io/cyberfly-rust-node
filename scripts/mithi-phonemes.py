"""Adapter between the pinned browser frontend and native espeak-ng. Input/output is JSON."""
import json
import sys
import types
from functools import lru_cache

import espeakng_loader
from phonemizer.backend import EspeakBackend
from phonemizer.backend.espeak.wrapper import EspeakWrapper

EspeakWrapper.set_library(espeakng_loader.get_library_path())
EspeakWrapper.set_data_path(espeakng_loader.get_data_path())

@lru_cache(maxsize=12)
def backend(lang):
    return EspeakBackend(lang, preserve_punctuation=True, with_stress=True, tie="^", language_switch="remove-flags")

bridge = types.ModuleType("mithi_js")
bridge.phonemize = lambda text, lang: backend(lang).phonemize([text], strip=False)[0]
sys.modules["mithi_js"] = bridge
from mithi_tts import frontend

text, lang = json.load(sys.stdin.buffer)
norm, phones = frontend.phonemes(text, lang)
ids = [0, *(frontend.VOCAB[c] for c in phones if c in frontend.VOCAB), 0]
words = frontend.words_of(text, norm)
owners, groups = frontend.token_words(ids)
print(json.dumps(dict(norm=norm, ids=ids, words=words, owners=owners, groups=groups)))
