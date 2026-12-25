#!/usr/bin/env python3
"""Phase 2C Slice 3 Empirical Bilingual EN/AR STT + Smart Turn v3.2 Shootout.

Compares:
  1. Current host comparator (:2023 Phonon-2 + Qwen3.5-2B polish)
  2. Qwen3-ASR-0.6B INT8 (sherpa-onnx 2.0.4, Apache-2.0, CPU 0 VRAM)
  3. Whisper large-v3-turbo-q5_0 (whisper.cpp, MIT, CPU 0 VRAM)
Plus measures Pipecat Smart Turn v3.2 ONNX completion probabilities on complete vs
mid-thought English and Egyptian Arabic clips.
"""

import json
import os
import re
import subprocess
import time
import urllib.request
import wave
from pathlib import Path

import numpy as np
import onnxruntime as ort
import sherpa_onnx

AUDIO_DIR = Path("/mnt/e/Models/sideline-eval/audio")
FIX_DIR = AUDIO_DIR / "fixtures"
QWEN_DIR = AUDIO_DIR / "qwen3-asr-0.6b-int8"
WHISPER_CLI = Path("/home/karim/whisper.cpp/build/bin/whisper-cli")
WHISPER_TURBO = AUDIO_DIR / "whisper-turbo/ggml-large-v3-turbo-q5_0.bin"
SMART_TURN_ONNX = AUDIO_DIR / "smart-turn-v3.2-cpu.onnx"

FIXTURES = [
    ("en_01_wake_point", "en", "complete", "Hey Sideline, point to the Wake Word field and explain what it does."),
    ("en_02_code_debug", "en", "complete", "Why is the Rust borrow checker rejecting this mutex lock on port 18901?"),
    ("en_03_mid_thought", "en", "incomplete", "Currently you gave me a very, uh, ununderstood, like a very"),
    ("en_04_mid_clause", "en", "incomplete", "Can you check the settings page and also"),
    ("en_05_short_done", "en", "complete", "How many windows are open right now?"),
    ("ar_01_eg_point", "ar", "complete", "يا سايدلاين، شاور على خانة الإعدادات وقولي بتعمل إيه."),
    ("ar_02_msa_explain", "ar", "complete", "ما هو الخطأ الظاهر على الشاشة الآن وكيف يمكنني إصلاحه؟"),
    ("ar_03_eg_mid", "ar", "incomplete", "ممكن تفتح الصفحة دي وتشوف لو كان في"),
    ("ar_04_eg_done", "ar", "complete", "كم عدد النوافذ المفتوحة على الجهاز دلوقتي؟"),
    ("human_ar1", "ar-human", "complete", None),
    ("human_codeswitch", "cs-human", "complete", None),
]


def norm_words(s: str) -> list[str]:
    s = s.lower()
    # Normalize Arabic alef/teh-marbuta/yaa variants lightly for fair WER
    for src, dst in [("أ", "ا"), ("إ", "ا"), ("آ", "ا"), ("ة", "ه"), ("ى", "ي")]:
        s = s.replace(src, dst)
    s = re.sub(r"[^\w\u0600-\u06FF]+", " ", s, flags=re.UNICODE)
    return [w for w in s.strip().split() if w]


def wer(ref: str, hyp: str) -> float:
    r = norm_words(ref)
    h = norm_words(hyp)
    if not r:
        return 0.0
    d = np.zeros((len(r) + 1, len(h) + 1), dtype=np.int32)
    for i in range(len(r) + 1):
        d[i, 0] = i
    for j in range(len(h) + 1):
        d[0, j] = j
    for i in range(1, len(r) + 1):
        for j in range(1, len(h) + 1):
            cost = 0 if r[i - 1] == h[j - 1] else 1
            d[i, j] = min(d[i - 1, j] + 1, d[i, j - 1] + 1, d[i - 1, j - 1] + cost)
    return float(d[len(r), len(h)]) / len(r)


def load_wav_16k(path: Path) -> np.ndarray:
    with wave.open(str(path), "rb") as w:
        assert w.getnchannels() == 1 and w.getsampwidth() == 2 and w.getframerate() == 16000, f"bad wav {path}"
        pcm = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16)
    return pcm.astype(np.float32) / 32768.0


def call_host_2023(wav_path: Path) -> tuple[str, float]:
    boundary = "----SidelineBenchBoundary"
    wav_bytes = wav_path.read_bytes()
    body = (
        f"--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n"
        f"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{wav_path.name}\"\r\n"
        f"Content-Type: audio/wav\r\n\r\n"
    ).encode() + wav_bytes + f"\r\n--{boundary}--\r\n".encode()
    req = urllib.request.Request(
        "http://127.0.0.1:2023/v1/audio/transcriptions",
        data=body,
        headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
    )
    t0 = time.perf_counter()
    try:
        raw = urllib.request.urlopen(req, timeout=15).read().decode("utf-8", errors="replace")
        ms = (time.perf_counter() - t0) * 1000.0
        txt = json.loads(raw).get("text", "").strip()
        return txt, ms
    except Exception as e:
        return f"<ERR: {e}>", (time.perf_counter() - t0) * 1000.0


def run_whisper_cpp(wav_path: Path) -> tuple[str, float]:
    t0 = time.perf_counter()
    p = subprocess.run(
        [
            str(WHISPER_CLI),
            "-m", str(WHISPER_TURBO),
            "-f", str(wav_path),
            "-l", "auto",
            "-t", "8",
            "--no-timestamps",
            "-nt",
        ],
        capture_output=True,
        text=True,
        timeout=30,
    )
    ms = (time.perf_counter() - t0) * 1000.0
    txt = " ".join(line.strip() for line in p.stdout.splitlines() if line.strip() and not line.startswith("["))
    return txt.strip(), ms


def build_qwen3_asr():
    return sherpa_onnx.OfflineRecognizer.from_qwen3_asr(
        conv_frontend=str(QWEN_DIR / "conv_frontend.onnx"),
        encoder=str(QWEN_DIR / "encoder.int8.onnx"),
        decoder=str(QWEN_DIR / "decoder.int8.onnx"),
        tokenizer=str(QWEN_DIR / "tokenizer"),
        num_threads=8,
        provider="cpu",
    )


def whisper_log_mel_8s(audio: np.ndarray) -> np.ndarray:
    max_s = 16000 * 8
    if len(audio) >= max_s:
        a = audio[-max_s:]
    else:
        a = np.pad(audio, (max_s - len(audio), 0), mode="constant")
    n_fft, hop, n_mels = 400, 160, 80
    padded = np.pad(a, (n_fft // 2, n_fft // 2), mode="reflect")
    hann = 0.5 * (1.0 - np.cos(2.0 * np.pi * np.arange(n_fft) / n_fft))
    # Slaney mel filterbank
    def hz2m(hz):
        return np.where(hz >= 1000.0, 15.0 + np.log(hz / 1000.0) / (np.log(6.4) / 27.0), hz / (200.0 / 3.0))
    def m2hz(m):
        return np.where(m >= 15.0, 1000.0 * np.exp((np.log(6.4) / 27.0) * (m - 15.0)), m * (200.0 / 3.0))
    m_pts = m2hz(np.linspace(hz2m(0.0), hz2m(8000.0), n_mels + 2))
    f_pts = np.linspace(0.0, 8000.0, n_fft // 2 + 1)
    fb = np.zeros((n_mels, n_fft // 2 + 1), dtype=np.float32)
    for m in range(n_mels):
        fl, fc, fr = m_pts[m], m_pts[m + 1], m_pts[m + 2]
        enorm = 2.0 / max(fr - fl, 1e-6)
        fb[m] = np.maximum(0.0, np.minimum((f_pts - fl) / max(fc - fl, 1e-6), (fr - f_pts) / max(fr - fc, 1e-6))) * enorm
    frames = np.lib.stride_tricks.sliding_window_view(padded, n_fft)[::hop][:800]
    spec = np.fft.rfft(frames * hann, axis=1)
    mag_sq = (spec.real ** 2 + spec.imag ** 2).astype(np.float32)
    mel = fb @ mag_sq.T
    log_spec = np.log10(np.maximum(mel, 1e-10))
    log_spec = np.maximum(log_spec, log_spec.max() - 8.0)
    log_spec = (log_spec + 4.0) / 4.0
    return log_spec[None, :, :].astype(np.float32)


def main():
    print("Loading Qwen3-ASR-0.6B INT8 (sherpa-onnx CPU)...")
    t_load = time.perf_counter()
    qwen = build_qwen3_asr()
    print(f"  loaded in {(time.perf_counter() - t_load)*1000:.0f} ms")

    st_sess = ort.InferenceSession(str(SMART_TURN_ONNX), providers=["CPUExecutionProvider"])

    rows = []
    for fid, lang, turn_lbl, ref in FIXTURES:
        wav_path = FIX_DIR / f"{fid}.wav"
        if not wav_path.exists():
            continue
        audio = load_wav_16k(wav_path)
        dur_s = len(audio) / 16000.0

        # 1. Host :2023 Phonon-2 + Qwen3.5-2B
        p_txt, p_ms = call_host_2023(wav_path)

        # 2. Qwen3-ASR-0.6B INT8 CPU
        t0 = time.perf_counter()
        s = qwen.create_stream()
        s.accept_waveform(16000, audio)
        qwen.decode_stream(s)
        q_txt = s.result.text.strip()
        q_ms = (time.perf_counter() - t0) * 1000.0

        # 3. Whisper large-v3-turbo-q5_0 CPU (includes CLI spawn; run warm model cost note)
        w_txt, w_ms = run_whisper_cpp(wav_path)

        # 4. Smart Turn v3.2 ONNX
        t_st = time.perf_counter()
        mel = whisper_log_mel_8s(audio)
        st_prob = float(st_sess.run(None, {"input_features": mel})[0][0][0])
        st_ms = (time.perf_counter() - t_st) * 1000.0

        row = {
            "id": fid,
            "lang": lang,
            "turn": turn_lbl,
            "dur_s": round(dur_s, 2),
            "ref": ref,
            "phonon_2023": {"text": p_txt, "ms": round(p_ms, 1), "wer": round(wer(ref, p_txt), 3) if ref else None},
            "qwen3_asr_06b": {"text": q_txt, "ms": round(q_ms, 1), "wer": round(wer(ref, q_txt), 3) if ref else None},
            "whisper_turbo": {"text": w_txt, "ms": round(w_ms, 1), "wer": round(wer(ref, w_txt), 3) if ref else None},
            "smart_turn_v32": {"prob": round(st_prob, 4), "ms": round(st_ms, 1)},
        }
        rows.append(row)
        print(f"\n[{fid}] ({lang}, {turn_lbl}, {dur_s:.2f}s) SmartTurn={st_prob:.3f} ({st_ms:.1f}ms)")
        if ref:
            print(f"  REF          : {ref}")
        print(f"  Phonon :2023 : {p_ms:6.0f}ms | WER={row['phonon_2023']['wer']} | {p_txt}")
        print(f"  Qwen3-ASR    : {q_ms:6.0f}ms | WER={row['qwen3_asr_06b']['wer']} | {q_txt}")
        print(f"  Whisper-Turbo: {w_ms:6.0f}ms | WER={row['whisper_turbo']['wer']} | {w_txt}")

    out_path = AUDIO_DIR / "shootout_2c3_results.json"
    out_path.write_text(json.dumps(rows, indent=2, ensure_ascii=False))
    print("\n=== SUMMARY ===")
    for eng in ("phonon_2023", "qwen3_asr_06b", "whisper_turbo"):
        en_w = [r[eng]["wer"] for r in rows if r["lang"] == "en" and r[eng]["wer"] is not None]
        ar_w = [r[eng]["wer"] for r in rows if r["lang"] == "ar" and r[eng]["wer"] is not None]
        ms_all = [r[eng]["ms"] for r in rows]
        print(
            f"{eng:14s} | EN WER={np.mean(en_w)*100:5.1f}% | AR WER={np.mean(ar_w)*100:5.1f}% "
            f"| p50={np.median(ms_all):5.0f}ms p95={np.percentile(ms_all, 95):5.0f}ms"
        )
    print(f"Saved full results -> {out_path}")


if __name__ == "__main__":
    main()
