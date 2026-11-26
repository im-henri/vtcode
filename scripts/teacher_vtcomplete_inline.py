#!/usr/bin/env python3
"""Have a large code model label training text for GPTComplete's small one.

A teacher model (by default Qwen2.5-Coder-1.5B, Apache-2.0) reads chunks of
the exported training stream. Where its tokens and the small model's agree
(the next token is spelled the same in both vocabularies and starts at the
same byte), its likeliest next tokens with their probabilities become a
soft target: the small model learns not only what came next but what else
was likely, which teaches it far more per token than the text alone.
Candidates are carried across by spelling: a teacher token whose bytes are
also a token of the small model stands for that token.

The labels go to `kd.bin` in the export directory, chunk by chunk, so a
stopped run continues where it left off. The graphics card rests between
chunks to stay under the temperature limit, as training does.

    python scripts/teacher_vtcomplete_inline.py DIR --tokens 50000000

`DIR` is the export directory (`subwords.bin`, `train.tok`). Nothing of the
teacher ships with the editor.
"""
import argparse
import os
import struct
import sys
import time

import numpy as np
import torch

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import train_vtcomplete_inline_attention as trainer  # noqa: E402

KD_MAGIC = b"VTKD1\0"
# Student tokens per chunk, and candidates kept per position.
CHUNK = 4096
CANDIDATES = 8
# Teacher candidates looked at before carrying them across.
LOOKED = 32


def byte_decoder():
    """The byte-level BPE alphabet (GPT-2 style): printable stand-ins for
    each byte, to read a teacher token's bytes from its string."""
    printable = list(range(ord("!"), ord("~") + 1)) + list(range(ord("¡"), ord("¬") + 1)) + list(range(ord("®"), ord("ÿ") + 1))
    codes = printable[:]
    extra = 0
    for byte in range(256):
        if byte not in printable:
            printable.append(byte)
            codes.append(256 + extra)
            extra += 1
    return {chr(code): byte for byte, code in zip(printable, codes)}


def teacher_spellings(tokenizer):
    """The bytes of every teacher token, or None for special tokens."""
    decoder = byte_decoder()
    spellings = []
    for text in tokenizer.convert_ids_to_tokens(list(range(len(tokenizer)))):
        if text is None or any(char not in decoder for char in text):
            spellings.append(None)
        else:
            spellings.append(bytes(decoder[char] for char in text))
    return spellings


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("directory")
    parser.add_argument("--teacher", default="Qwen/Qwen2.5-Coder-1.5B")
    parser.add_argument("--tokens", type=int, default=50_000_000, help="training tokens to label, spread over the stream")
    parser.add_argument("--cool", help="file holding the temperature limit (65 without it)")
    arguments = parser.parse_args()

    from transformers import AutoModelForCausalLM, AutoTokenizer

    directory = arguments.directory
    spellings = trainer.read_subwords(open(f"{directory}/subwords.bin", "rb").read())
    start_token = len(spellings) - 1  # The document start: no bytes.
    student_id = {spelling: index for index, spelling in enumerate(spellings) if spelling}
    stream = np.memmap(f"{directory}/train.tok", dtype=trainer.TOKEN, mode="r")
    count = len(stream)

    tokenizer = AutoTokenizer.from_pretrained(arguments.teacher)
    device = "cuda"
    model = AutoModelForCausalLM.from_pretrained(arguments.teacher, dtype=torch.float16).to(device).eval()
    carried = torch.full((len(tokenizer),), 65535, dtype=torch.int64)
    for index, spelling in enumerate(teacher_spellings(tokenizer)):
        if spelling and spelling in student_id:
            carried[index] = student_id[spelling]
    carried = carried.to(device)
    print(f"{int((carried != 65535).sum())} of {len(tokenizer)} teacher tokens are also student tokens", flush=True)
    separator = tokenizer.eos_token_id

    chunks = max(1, arguments.tokens // CHUNK)
    low, high = trainer.MARGIN, count - trainer.MARGIN - CHUNK - 2
    starts = np.linspace(low, high, chunks).astype(np.int64)
    # Labelled in a spread order (a stride near the golden ratio), so that
    # the chunks done when a run is stopped early cover the whole stream.
    stride = max(1, int(chunks * 0.6180339887))
    while np.gcd(stride, chunks) != 1:
        stride += 1
    starts = starts[(np.arange(chunks) * stride) % chunks]
    record = np.dtype([("ids", "<u2", (CHUNK, CANDIDATES)), ("probs", "<f2", (CHUNK, CANDIDATES))])
    path = f"{directory}/kd.bin"
    header = len(KD_MAGIC) + 12 + 8 * chunks
    if os.path.exists(path):
        done = (os.path.getsize(path) - header) // record.itemsize
        out = open(path, "r+b")
        out.seek(header + done * record.itemsize)
        out.truncate()
        print(f"continuing after {done} of {chunks} chunks", flush=True)
    else:
        done = 0
        out = open(path, "wb")
        out.write(KD_MAGIC)
        out.write(struct.pack("<III", CHUNK, CANDIDATES, chunks))
        out.write(starts.astype("<u8").tobytes())

    cooler = trainer.Cooler(arguments.cool)
    began, aligned_total, positions_total = time.time(), 0, 0
    for chunk in range(done, chunks):
        start = int(starts[chunk])
        tokens = np.asarray(stream[start : start + CHUNK])["token"].astype(np.int64)
        ids = np.full((CHUNK, CANDIDATES), 65535, dtype=np.uint16)
        probs = np.zeros((CHUNK, CANDIDATES), dtype=np.float16)
        # The chunk as documents' pieces: the teacher reads each piece's
        # text, with its own end-of-text token between documents.
        pieces, piece = [], []
        for at, token in enumerate(tokens):
            if token == start_token:
                if piece:
                    pieces.append(piece)
                piece = []
            else:
                piece.append(at)
        if piece:
            pieces.append(piece)
        for piece in pieces:
            raw = b"".join(spellings[tokens[at]] for at in piece)
            text = raw.decode("utf-8", errors="replace")
            if len(text.encode("utf-8")) != len(raw) or len(raw) < 16:
                continue  # Not clean text (or cut mid-character): no labels.
            # Byte offset where each student token starts.
            offsets = np.cumsum([0] + [len(spellings[tokens[at]]) for at in piece])
            encoded = tokenizer(text, return_offsets_mapping=True, add_special_tokens=False)
            teacher_ids = encoded["input_ids"]
            if len(teacher_ids) < 2 or len(teacher_ids) > 16384:
                continue
            # Character offsets to byte offsets.
            char_bytes = np.cumsum([0] + [len(char.encode("utf-8")) for char in text])
            spans = [(int(char_bytes[a]), int(char_bytes[b])) for a, b in encoded["offset_mapping"]]
            # Teacher position whose next token starts at a byte, and the
            # bytes of the token that does.
            ending = {}
            for position in range(len(spans) - 1):
                ending[spans[position + 1][0]] = (position, raw[spans[position + 1][0] : spans[position + 1][1]])
            wanted, places = [], []
            for index, at in enumerate(piece):
                begin = int(offsets[index])
                found = ending.get(begin)
                if found and found[1] == spellings[tokens[at]]:
                    wanted.append(found[0])
                    places.append(at)
            positions_total += len(piece)
            if not wanted:
                continue
            with torch.no_grad():
                inputs = torch.tensor([[separator] + teacher_ids], device=device)
                hidden = model.model(inputs).last_hidden_state[0, 1:]
                rows = hidden[torch.tensor(wanted, device=device)]
                chances = (model.lm_head(rows).float()).softmax(-1)
                top, which = chances.topk(LOOKED, -1)
                mapped = carried[which]
                top = top.masked_fill(mapped == 65535, 0.0)
                order = top.argsort(-1, descending=True)[:, :CANDIDATES]
                top, mapped = top.gather(1, order), mapped.gather(1, order)
            ids[places] = mapped.cpu().numpy().astype(np.uint16)
            probs[places] = top.cpu().numpy().astype(np.float16)
            aligned_total += len(places)
        out.write(ids.tobytes())
        out.write(probs.tobytes())
        if chunk % 50 == 0:
            out.flush()
            spent = time.time() - began
            print(
                f"chunk {chunk + 1}/{chunks}  {spent / 60:.1f} min  labelled {aligned_total / max(positions_total, 1):.1%} of positions"
                f"{f'  {cooler.heat:.0f} C' if cooler.heat is not None else ''}",
                flush=True,
            )
        cooler.pause()
    out.close()
    print(f"wrote {path}", flush=True)


if __name__ == "__main__":
    main()
