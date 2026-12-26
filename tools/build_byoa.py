# -*- coding: utf-8 -*-
"""
《家族计画 ～追忆～》离线 BYOA 外置资产构建管线 (Batch 2A-1)

功能：
1. Archive/       : 原盘 8 大 SM2MPX10 封包自包含只读复制与 SHA-256 逐字节一致性校验（严禁物理合并 GGD 与 GGD2）
2. patch/i18n_zh.idx : 全量解密 41 个 ISF 剧本，离线解码 isf_sc.bin (CSecDic)，生成 KZTX0001 只读扁平译文索引并执行 0 乱码/0 冲突/0 碰撞校验
3. patch/lang_zh/ & patch/lang_jp/ : 提取双语净版图像覆写包（统一小写 <stem>.ggd 兼容 iOS APFS）并多线程全量 GGD 解码验证（含假 Alpha 守卫检查）
4. movie/         : 并行调用 ffmpeg 将 3 个原盘 .MPG 转码为 Godot 4.3 原生 Theora+Vorbis .ogv 并以 ffprobe 核验
5. manifest.sha256: 多线程生成全量资产 SHA-256 清单（统一 `/` 路径）并输出构建报告 JSON

绝对红线：原盘目录绝对只读，绝不做任何修改、重命名或删除。
"""
import argparse
import collections
import concurrent.futures
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import time
from pathlib import Path
from typing import Dict, List, Optional, Tuple

# ==============================================================================
# 常量配置
# ==============================================================================
DEFAULT_RAW_DIR = Path(r"U:\anti\yz\raw_games\家族计画 ～追忆～")
DEFAULT_OUT_DIR = Path(r"U:\anti\yz\projects\kazoku_keikaku_BYOA")
DEFAULT_SUMMARY_JSON = Path(r"U:\anti\yz\scratchpad\261226\byoa_build_summary.json")

ARCHIVE_NAMES = ["ISF", "GGD", "GGD2", "DATA", "WMSC", "SE", "VOICE1", "VOICE2"]

# 来自 补丁\原版备份\GGD 的 14 张日文片尾 Staff 图（现版 GGD 已被替换为英文）
JP_STAFF_FROM_BACKUP_GGD = [
    "BAD1.GG2", "BAD2.GG2", "BAD3.GG2", "BAD4.GG2", "BAD5.GG2", "BAD6.GG2", "BAD7.GG2",
    "S_KYOP.GG2", "S_P1.GG2", "S_P2.GG2", "S_P3.GG2", "S_P4.GG2", "S_P5.GG2", "S_P6.GG2",
]

# 来自 GGD2 的 10 张日文片尾声优/Staff 图（现版 GGD 同名条目为英文）
JP_STAFF_FROM_GGD2 = [
    "BAD11.GG2", "BAD12.GG2", "BAD21.GG2", "BAD31.GG2", "BAD32.GG2",
    "BAD41.GG2", "BAD42.GG2", "BAD51.GG2", "BAD52.GG2", "BAD61.GG2",
]

# 来自 补丁\原版备份\GGD 的 29 张日文 UI/遗书/缩略图（现版 GGD 已被替换为英文）
JP_UI_FROM_BACKUP_GGD = [
    "CG1_CU.GGD", "CG1_OF.GGD", "CG1_ON.GGD",
    "CG2_BAO.GGD", "CG2_BCH.GGD", "CG2_BJN.GGD", "CG2_BMS.GGD",
    "CG2_BMT.GGD", "CG2_BST.GGD", "CG2_DGB.GGD", "CG2_NBB.GGD",
    "EYE01.GGD", "EYE02.GGD",
    "KA_O_CL.GGD", "KA_O_H.GGD", "KA_O_ON.GGD", "KA_O_TE.GGD", "KA_O_TU.GGD",
    "KA_S_CL.GGD", "KA_S_H.GGD", "KA_S_ON.GGD", "KA_S_TU.GGD", "KA_T_P.GGD",
    "MODORU.GGD",
    "T_A.GG2", "T_C.GG2", "T_J.GG2", "T_M.GG2", "T_S.GG2",
]

MOVIES = [
    ("DOLOGO.MPG", "dologo.ogv"),
    ("FAM_OP.MPG", "fam_op.ogv"),
    ("FAM_OPHQ.MPG", "fam_ophq.ogv"),
]

# 标准 FIPS-197 AES-128 S-Box 与轮常量
SBOX = [
    0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
    0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
    0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
    0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
    0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
    0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
    0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
    0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
    0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
    0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
    0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
    0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
    0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
    0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
    0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
    0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16,
]
RCON = [0x00,0x01,0x02,0x04,0x08,0x10,0x20,0x40,0x80,0x1b,0x36]
XTIME_TBL = [(((a << 1) ^ 0x1b) & 0xff) if (a & 0x80) else (a << 1) for a in range(256)]


# ==============================================================================
# 通用工具函数
# ==============================================================================
def sha256_file(path: Path, buf_size: int = 1024 * 1024) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(buf_size)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def fnv1a_64(data: bytes) -> int:
    """标准 FNV-1a 64-bit 哈希"""
    h = 0xCBF29CE484222325
    for b in data:
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def parse_sm2mpx10_toc(path: Path) -> List[Tuple[str, int, int]]:
    """读取 SM2MPX10 封包索引表，校验 Magic 并返回 [(name, offset, size), ...]"""
    with path.open("rb") as f:
        hdr = f.read(32)
        if len(hdr) < 32 or hdr[:8] != b"SM2MPX10":
            raise ValueError(f"非法 SM2MPX10 封包头: {path}")
        count = struct.unpack_from("<I", hdr, 8)[0]
        toc_off = struct.unpack_from("<I", hdr, 28)[0]
        f.seek(toc_off)
        raw = f.read(count * 20)
        if len(raw) != count * 20:
            raise ValueError(f"SM2MPX10 索引表截断: {path}")
        res = []
        for i in range(count):
            rec = raw[i * 20 : (i + 1) * 20]
            name = rec[:12].split(b"\x00", 1)[0].decode("ascii", errors="strict")
            off, sz = struct.unpack_from("<II", rec, 12)
            res.append((name, off, sz))
        return res


def extract_sm2mpx10_map(path: Path, wanted_upper: set) -> Dict[str, bytes]:
    """按需从 SM2MPX10 封包中提取指定条目（键为大写全名）"""
    toc = parse_sm2mpx10_toc(path)
    out: Dict[str, bytes] = {}
    with path.open("rb") as f:
        for name, off, sz in toc:
            up = name.upper()
            if up in wanted_upper:
                f.seek(off)
                data = f.read(sz)
                if len(data) != sz:
                    raise ValueError(f"提取 {path.name}/{name} 字节截断")
                out[up] = data
    missing = wanted_upper - set(out.keys())
    if missing:
        raise FileNotFoundError(f"封包 {path} 缺失条目: {sorted(missing)}")
    return out


# ==============================================================================
# 纯 Python PE 偏移读取 + ISF 双层解密器
# ==============================================================================
class PeReader:
    """轻量只读 PE32 节表解析器（零第三方依赖）"""
    def __init__(self, path: Path):
        self.raw = path.read_bytes()
        if self.raw[:2] != b"MZ":
            raise ValueError(f"非法 PE 文件: {path}")
        pe_off = struct.unpack_from("<I", self.raw, 0x3C)[0]
        if self.raw[pe_off : pe_off + 4] != b"PE\x00\x00":
            raise ValueError(f"非法 PE 签名: {path}")
        num_sec = struct.unpack_from("<H", self.raw, pe_off + 6)[0]
        opt_sz = struct.unpack_from("<H", self.raw, pe_off + 20)[0]
        self.image_base = struct.unpack_from("<I", self.raw, pe_off + 24 + 28)[0]
        sec_off = pe_off + 24 + opt_sz
        self.sections = []
        for i in range(num_sec):
            s = sec_off + i * 40
            vsize, vaddr, rsize, roff = struct.unpack_from("<IIII", self.raw, s + 8)
            self.sections.append((vaddr, max(vsize, rsize), roff))

    def read_va(self, va: int, size: int) -> bytes:
        rva = va - self.image_base
        for vaddr, span, roff in self.sections:
            if vaddr <= rva < vaddr + span:
                foff = roff + (rva - vaddr)
                return self.raw[foff : foff + size]
        raise ValueError(f"无法映射 VA 0x{va:08X}")


class IsfDecryptor:
    """精确复现 KIZUNAR.EXE SECRETFILTER100a (0x444BF0) + 第 2 层 ROR2/XOR/NOT (0x434C4C)"""
    def __init__(self, exe_path: Path):
        pe = PeReader(exe_path)
        self.tbl = pe.read_va(0x474218, 0x600)
        self.alpha = pe.read_va(0x474A1C, 36)
        self.inv = pe.read_va(0x474A44, 36)
        self.footer_sig = pe.read_va(0x474A68, 16)
        self.init_key = self._derive_init_key()

    def _to_idx(self, ch: int) -> int:
        if 0x30 <= ch <= 0x39:
            return self.inv[ch - 0x30]
        if 0x41 <= ch <= 0x5A:
            return self.inv[ch - 0x37]
        if 0x61 <= ch <= 0x7A:
            return self.inv[ch - 0x57]
        return 0

    def _from_idx(self, v: int) -> int:
        return self.alpha[v % 36]

    def _derive_init_key(self) -> bytes:
        len_chars = bytes(
            self._from_idx(self._to_idx(self.tbl[0x500 + i]) - self._to_idx(self.tbl[0x100 + i]))
            for i in range(2)
        )
        key_len = int(len_chars.decode("latin1"), 16)
        return bytes(
            self._from_idx(self._to_idx(self.tbl[0x510 + i]) - self._to_idx(self.tbl[0x110 + i]))
            for i in range(key_len)
        )

    def _step_key(self, row: int, cur_key: bytes) -> bytes:
        r = (row & 0x3F) * 16
        return bytes(
            self._from_idx(self._to_idx(cur_key[i]) + self._to_idx(self.tbl[r + i]))
            for i in range(len(cur_key))
        )

    def decrypt_code(self, data: bytes) -> bytes:
        buf = bytearray(data)
        if len(buf) >= 16 and bytes(b ^ 0x80 for b in buf[-16:]) == self.footer_sig:
            payload_len = len(buf) - 16
            cur_key = self._step_key(0, self.init_key)
            klen = len(cur_key)
            row = 0
            ki = 0
            for i in range(payload_len):
                buf[i] ^= cur_key[ki]
                ki += 1
                if ki >= klen:
                    ki = 0
                    row += 1
                    cur_key = self._step_key(row, cur_key)
            buf = buf[:payload_len]

        hdr_end = struct.unpack_from("<I", buf, 0)[0]
        magic_be = (buf[4] << 8) | buf[5]
        key_b = buf[6]
        if magic_be == 0x89CE:
            for i in range(8, len(buf)):
                buf[i] ^= key_b
        elif magic_be == 0x9597:
            for i in range(8, len(buf)):
                v = buf[i]
                buf[i] = (v >> 2) | ((v << 6) & 0xFF)
        elif magic_be == 0x97D1:
            for i in range(8, len(buf)):
                buf[i] = (~buf[i]) & 0xFF
        elif magic_be == 0x8DF7:
            pass
        else:
            raise ValueError(f"未知 ISF 第 2 层魔数: 0x{magic_be:04X}")
        return bytes(buf[hdr_end:])


# ==============================================================================
# CSecDic (isf_sc.bin) 纯 Python AES-128-CFB 解密（支持多进程批量加速）
# ==============================================================================
def aes128_expand_key(key16: bytes) -> List[List[int]]:
    w = list(key16)
    sbox = SBOX
    rcon = RCON
    for i in range(4, 44):
        t0, t1, t2, t3 = w[(i - 1) * 4 : i * 4]
        if (i & 3) == 0:
            t0, t1, t2, t3 = sbox[t1] ^ rcon[i >> 2], sbox[t2], sbox[t3], sbox[t0]
        p = (i - 4) * 4
        w.append(w[p] ^ t0)
        w.append(w[p + 1] ^ t1)
        w.append(w[p + 2] ^ t2)
        w.append(w[p + 3] ^ t3)
    return [w[r * 16 : (r + 1) * 16] for r in range(11)]


def aes128_encrypt_block(block16: bytes, rk: List[List[int]]) -> bytes:
    sbox = SBOX
    xt = XTIME_TBL
    k0 = rk[0]
    s0 = block16[0] ^ k0[0]; s1 = block16[1] ^ k0[1]; s2 = block16[2] ^ k0[2]; s3 = block16[3] ^ k0[3]
    s4 = block16[4] ^ k0[4]; s5 = block16[5] ^ k0[5]; s6 = block16[6] ^ k0[6]; s7 = block16[7] ^ k0[7]
    s8 = block16[8] ^ k0[8]; s9 = block16[9] ^ k0[9]; s10 = block16[10] ^ k0[10]; s11 = block16[11] ^ k0[11]
    s12 = block16[12] ^ k0[12]; s13 = block16[13] ^ k0[13]; s14 = block16[14] ^ k0[14]; s15 = block16[15] ^ k0[15]

    for r in range(1, 10):
        # SubBytes + ShiftRows
        a0, a1, a2, a3 = sbox[s0], sbox[s5], sbox[s10], sbox[s15]
        b0, b1, b2, b3 = sbox[s4], sbox[s9], sbox[s14], sbox[s3]
        c0, c1, c2, c3 = sbox[s8], sbox[s13], sbox[s2], sbox[s7]
        d0, d1, d2, d3 = sbox[s12], sbox[s1], sbox[s6], sbox[s11]
        kr = rk[r]
        # MixColumns + AddRoundKey
        t = a0 ^ a1 ^ a2 ^ a3
        s0 = a0 ^ t ^ xt[a0 ^ a1] ^ kr[0]
        s1 = a1 ^ t ^ xt[a1 ^ a2] ^ kr[1]
        s2 = a2 ^ t ^ xt[a2 ^ a3] ^ kr[2]
        s3 = a3 ^ t ^ xt[a3 ^ a0] ^ kr[3]

        t = b0 ^ b1 ^ b2 ^ b3
        s4 = b0 ^ t ^ xt[b0 ^ b1] ^ kr[4]
        s5 = b1 ^ t ^ xt[b1 ^ b2] ^ kr[5]
        s6 = b2 ^ t ^ xt[b2 ^ b3] ^ kr[6]
        s7 = b3 ^ t ^ xt[b3 ^ b0] ^ kr[7]

        t = c0 ^ c1 ^ c2 ^ c3
        s8 = c0 ^ t ^ xt[c0 ^ c1] ^ kr[8]
        s9 = c1 ^ t ^ xt[c1 ^ c2] ^ kr[9]
        s10 = c2 ^ t ^ xt[c2 ^ c3] ^ kr[10]
        s11 = c3 ^ t ^ xt[c3 ^ c0] ^ kr[11]

        t = d0 ^ d1 ^ d2 ^ d3
        s12 = d0 ^ t ^ xt[d0 ^ d1] ^ kr[12]
        s13 = d1 ^ t ^ xt[d1 ^ d2] ^ kr[13]
        s14 = d2 ^ t ^ xt[d2 ^ d3] ^ kr[14]
        s15 = d3 ^ t ^ xt[d3 ^ d0] ^ kr[15]

    k10 = rk[10]
    return bytes((
        sbox[s0] ^ k10[0],  sbox[s5] ^ k10[1],  sbox[s10] ^ k10[2], sbox[s15] ^ k10[3],
        sbox[s4] ^ k10[4],  sbox[s9] ^ k10[5],  sbox[s14] ^ k10[6], sbox[s3] ^ k10[7],
        sbox[s8] ^ k10[8],  sbox[s13] ^ k10[9], sbox[s2] ^ k10[10], sbox[s7] ^ k10[11],
        sbox[s12] ^ k10[12], sbox[s1] ^ k10[13], sbox[s6] ^ k10[14], sbox[s11] ^ k10[15],
    ))


def _worker_decrypt_cfb_batch(batch: List[Tuple[bytes, bytes, bytes, int, bytes]]) -> List[Tuple[bytes, bytes]]:
    """多进程子任务：批量解密 (store_key, h_lo, h_hi, vlen, ct)"""
    res = []
    for store_key, h_lo, h_hi, vlen, ct in batch:
        rk = aes128_expand_key(h_hi)
        iv = h_lo
        out = bytearray()
        n = len(ct)
        i = 0
        while i < n:
            ks = aes128_encrypt_block(iv, rk)
            blk = ct[i : i + 16]
            for j in range(len(blk)):
                out.append(blk[j] ^ ks[j])
            if len(blk) == 16:
                iv = blk
            i += 16
        res.append((store_key, bytes(out[:vlen])))
    return res


def csec_key_parts(query_utf8: bytes) -> Tuple[bytes, bytes, bytes]:
    """计算 kzn_sc.dll LE32-SHA256 的 (key_id, h_lo, h_hi)"""
    h_be = hashlib.sha256(query_utf8).digest()
    h = struct.pack("<8I", *struct.unpack(">8I", h_be))
    h_lo = h[:16]
    h_hi = h[16:]
    kid = bytes(a ^ b for a, b in zip(h_lo, h_hi))
    return kid, h_lo, h_hi


class CSecDicIndex:
    def __init__(self, bin_path: Path):
        raw = bin_path.read_bytes()
        self.file_size = len(raw)
        self.entries: Dict[bytes, Tuple[int, bytes]] = {}
        self.dup_keys = 0
        pos = 0
        count = 0
        while pos + 20 <= len(raw):
            kid = raw[pos : pos + 16]
            vlen = struct.unpack_from("<I", raw, pos + 16)[0]
            padded = (vlen + 3) & ~3
            if pos + 20 + padded > len(raw):
                break
            ct = raw[pos + 20 : pos + 20 + padded]
            if kid in self.entries:
                self.dup_keys += 1
            self.entries[kid] = (vlen, ct)
            pos += 20 + padded
            count += 1
        self.total_records = count
        self.trailing_bytes = len(raw) - pos
        if self.trailing_bytes != 0:
            raise ValueError(f"isf_sc.bin 存在 {self.trailing_bytes} 未解析尾字节！")


# ==============================================================================
# GGD 解码验证器 (~FULL / GGA00000，含 TITLE 缺 1 像素与假 Alpha 全 0 守卫)
# ==============================================================================
def decode_ggd_verify(path_str: str) -> dict:
    """完整解码单个 GGD 文件并校验像素流与 Alpha 通道"""
    p = Path(path_str)
    data = p.read_bytes()
    n_in = len(data)
    if data[:4] == b"\xB9\xAA\xB3\xB3":
        w, h = struct.unpack_from("<HH", data, 4)
        stride = ((w * 3 + 3) // 4) * 4
        expected = stride * h
        out = bytearray(expected)
        pos = 8
        di = 0
        while di < expected and pos < n_in:
            cmd = data[pos]; pos += 1
            if cmd == 0:
                cnt = data[pos]; pos += 1
                if cnt > 0:
                    px = out[di - 3 : di]
                    out[di : di + cnt * 3] = px * cnt
                    di += cnt * 3
            elif cmd == 1:
                cnt = data[pos]; dist = data[pos + 1]; pos += 2
                nbytes = cnt * 3
                if nbytes > 0:
                    src = di - dist * 3
                    if src + nbytes <= di:
                        out[di : di + nbytes] = out[src : src + nbytes]
                        di += nbytes
                    else:
                        for _ in range(nbytes):
                            out[di] = out[src]; di += 1; src += 1
            elif cmd == 2:
                cnt = data[pos]
                dist = data[pos + 1] | (data[pos + 2] << 8)
                pos += 3
                nbytes = cnt * 3
                if nbytes > 0:
                    src = di - dist * 3
                    if src + nbytes <= di:
                        out[di : di + nbytes] = out[src : src + nbytes]
                        di += nbytes
                    else:
                        for _ in range(nbytes):
                            out[di] = out[src]; di += 1; src += 1
            elif cmd == 3:
                dist = data[pos]; pos += 1
                src = di - dist * 3
                out[di : di + 3] = out[src : src + 3]
                di += 3
            elif cmd == 4:
                dist = data[pos] | (data[pos + 1] << 8); pos += 2
                src = di - dist * 3
                out[di : di + 3] = out[src : src + 3]
                di += 3
            else:
                nbytes = (cmd - 4) * 3
                out[di : di + nbytes] = data[pos : pos + nbytes]
                pos += nbytes
                di += nbytes
        if di != expected or pos != n_in:
            raise ValueError(f"{p.name}: FULL 解码异常 di={di}/{expected}, pos={pos}/{n_in}")
        return {
            "name": p.name, "size": n_in, "fmt": "~FULL", "w": w, "h": h,
            "has_alpha": False, "fake_alpha_guard": False, "short_bytes": 0,
        }

    elif data[:8] == b"GGA00000":
        w, h, _ = struct.unpack_from("<hhH", data, 8)
        bpp, flags = struct.unpack_from("<BB", data, 14)
        px_off, px_sz, _, ex_sz = struct.unpack_from("<IIII", data, 16)
        if bpp != 32 or ex_sz != 0:
            raise ValueError(f"{p.name}: 非预期 GGA0 参数 bpp={bpp}, ex_sz={ex_sz}")
        expected = w * h * 4
        out = bytearray(expected)
        pos = px_off
        end_in = px_off + px_sz
        di = 0
        row_bytes = w * 4
        while pos < end_in:
            cmd = data[pos]; pos += 1
            if cmd >= 12:
                nbytes = (cmd - 11) * 4
                out[di : di + nbytes] = data[pos : pos + nbytes]
                pos += nbytes; di += nbytes
            elif cmd == 0:
                cnt = data[pos]; pos += 1
                if cnt > 0:
                    px = out[di - 4 : di]
                    out[di : di + cnt * 4] = px * cnt
                    di += cnt * 4
            elif cmd == 1:
                cnt = data[pos] | (data[pos + 1] << 8); pos += 2
                if cnt > 0:
                    px = out[di - 4 : di]
                    out[di : di + cnt * 4] = px * cnt
                    di += cnt * 4
            elif cmd == 2:
                dist = data[pos]; pos += 1
                src = di - (dist << 2)
                out[di : di + 4] = out[src : src + 4]
                di += 4
            elif cmd == 3:
                dist = data[pos] | (data[pos + 1] << 8); pos += 2
                src = di - (dist << 2)
                out[di : di + 4] = out[src : src + 4]
                di += 4
            elif cmd == 4:
                dist = data[pos]; cnt = data[pos + 1]; pos += 2
                nbytes = cnt * 4
                if nbytes > 0:
                    src = di - (dist << 2)
                    if src + nbytes <= di:
                        out[di : di + nbytes] = out[src : src + nbytes]; di += nbytes
                    else:
                        for _ in range(nbytes):
                            out[di] = out[src]; di += 1; src += 1
            elif cmd == 5:
                dist = data[pos]; cnt = data[pos + 1] | (data[pos + 2] << 8); pos += 3
                nbytes = cnt * 4
                if nbytes > 0:
                    src = di - (dist << 2)
                    if src + nbytes <= di:
                        out[di : di + nbytes] = out[src : src + nbytes]; di += nbytes
                    else:
                        for _ in range(nbytes):
                            out[di] = out[src]; di += 1; src += 1
            elif cmd == 6:
                dist = data[pos] | (data[pos + 1] << 8); cnt = data[pos + 2]; pos += 3
                nbytes = cnt * 4
                if nbytes > 0:
                    src = di - (dist << 2)
                    if src + nbytes <= di:
                        out[di : di + nbytes] = out[src : src + nbytes]; di += nbytes
                    else:
                        for _ in range(nbytes):
                            out[di] = out[src]; di += 1; src += 1
            elif cmd == 7:
                dist = data[pos] | (data[pos + 1] << 8)
                cnt = data[pos + 2] | (data[pos + 3] << 8)
                pos += 4
                nbytes = cnt * 4
                if nbytes > 0:
                    src = di - (dist << 2)
                    if src + nbytes <= di:
                        out[di : di + nbytes] = out[src : src + nbytes]; di += nbytes
                    else:
                        for _ in range(nbytes):
                            out[di] = out[src]; di += 1; src += 1
            elif cmd == 8:
                out[di : di + 4] = out[di - 4 : di]; di += 4
            elif cmd == 9:
                src = di - row_bytes
                out[di : di + 4] = out[src : src + 4]; di += 4
            elif cmd == 10:
                src = di - row_bytes - 4
                out[di : di + 4] = out[src : src + 4]; di += 4
            elif cmd == 11:
                src = di - row_bytes + 4
                out[di : di + 4] = out[src : src + 4]; di += 4

        if di > expected or pos != end_in or end_in != n_in:
            raise ValueError(f"{p.name}: GGA0 解码异常 di={di}/{expected}, pos={pos}/{end_in}/{n_in}")
        has_alpha = bool(flags & 1)
        alpha_max = max(out[3::4]) if has_alpha and expected > 0 else 255
        fake_alpha_guard = bool(has_alpha and alpha_max == 0)
        return {
            "name": p.name, "size": n_in, "fmt": "GGA00000", "w": w, "h": h,
            "has_alpha": has_alpha, "fake_alpha_guard": fake_alpha_guard,
            "short_bytes": expected - di,
        }
    else:
        raise ValueError(f"{p.name}: 未知图像魔数 {data[:8].hex()}")


# ==============================================================================
# 任务 1：Archive/ 自包含只读复制与逐字节校验
# ==============================================================================
def build_archives(raw_dir: Path, out_dir: Path, workers: int) -> dict:
    print("[Step 1/5] 复制并校验 8 个原盘 SM2MPX10 封包 (严禁物理合并 GGD 与 GGD2)...")
    arc_dir = out_dir / "Archive"
    arc_dir.mkdir(parents=True, exist_ok=True)

    def _copy_and_verify(name: str) -> dict:
        src = raw_dir / name
        dst = arc_dir / name
        if not src.is_file():
            raise FileNotFoundError(f"原盘封包缺失: {src}")
        src_sz = src.stat().st_size
        toc = parse_sm2mpx10_toc(src)
        need_copy = True
        if dst.is_file() and dst.stat().st_size == src_sz:
            if sha256_file(src) == sha256_file(dst):
                need_copy = False
        if need_copy:
            with src.open("rb") as fi, dst.open("wb") as fo:
                shutil.copyfileobj(fi, fo, length=4 * 1024 * 1024)
        dst_sz = dst.stat().st_size
        if dst_sz != src_sz:
            raise RuntimeError(f"封包 {name} 复制后字节数不匹配: {dst_sz} != {src_sz}")
        src_sha = sha256_file(src)
        dst_sha = sha256_file(dst)
        if src_sha != dst_sha:
            raise RuntimeError(f"封包 {name} SHA-256 不一致！")
        return {
            "name": name, "size": dst_sz, "entries": len(toc),
            "sha256": dst_sha, "copied": need_copy,
        }

    results = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(4, workers)) as ex:
        for r in ex.map(_copy_and_verify, ARCHIVE_NAMES):
            results.append(r)
            print(f"  [OK] Archive/{r['name']:7s}  {r['size']:>12,} B  entries={r['entries']:5d}  sha256={r['sha256'][:12]}...")

    total_bytes = sum(r["size"] for r in results)
    return {"files": results, "total_bytes": total_bytes}


# ==============================================================================
# 任务 2：离线解码 isf_sc.bin 并构建 patch/i18n_zh.idx (KZTX0001)
# ==============================================================================
def build_i18n_index(raw_dir: Path, out_dir: Path, workers: int) -> dict:
    print("[Step 2/5] 解密 41 个 ISF + 离线解码 isf_sc.bin -> patch/i18n_zh.idx (KZTX0001)...")
    t0 = time.time()
    dic = CSecDicIndex(raw_dir / "isf_sc.bin")
    dec = IsfDecryptor(raw_dir / "KIZUNAR.EXE")
    isf_toc = parse_sm2mpx10_toc(raw_dir / "ISF")

    stats = collections.defaultdict(lambda: [0, 0, 0, 0])  # [total, hit_ctx, hit_plain, miss]
    parse_errors = {"0x2B": 0, "0xD6": 0}
    # store_key_bytes -> (h_lo, h_hi, vlen, ct, kid)
    pending_decrypt: Dict[bytes, Tuple[bytes, bytes, int, bytes, bytes]] = {}
    hit_kids = set()
    plain_fallback_extra = 0

    def register_hit(store_key: bytes, kid: bytes, h_lo: bytes, h_hi: bytes) -> None:
        hit_kids.add(kid)
        if store_key not in pending_decrypt:
            vlen, ct = dic.entries[kid]
            pending_decrypt[store_key] = (h_lo, h_hi, vlen, ct, kid)

    def lookup(cat: str, sjis_b: bytes, tail32: Optional[bytes] = None) -> None:
        nonlocal plain_fallback_extra
        if not sjis_b:
            return
        u8 = sjis_b.decode("cp932", errors="strict").encode("utf-8")
        stats[cat][0] += 1

        if tail32 is not None:
            # 查询原版 isf_sc.bin 用大写十六进制（严格匹配 kzn_sc.dll）
            ctx_query = u8 + ("//" + tail32.hex().upper()).encode("ascii")
            kid, h_lo, h_hi = csec_key_parts(ctx_query)
            if kid in dic.entries:
                stats[cat][1] += 1
                # 写入 KZTX0001 规范化为小写十六进制
                ctx_store = u8 + ("//" + tail32.hex().lower()).encode("ascii")
                register_hit(ctx_store, kid, h_lo, h_hi)
                # 若同原文的纯键也在字典中，一并收录作回退纯键
                kid_p, h_lo_p, h_hi_p = csec_key_parts(u8)
                if kid_p in dic.entries and u8 not in pending_decrypt:
                    plain_fallback_extra += 1
                    register_hit(u8, kid_p, h_lo_p, h_hi_p)
                return

        kid, h_lo, h_hi = csec_key_parts(u8)
        if kid in dic.entries:
            stats[cat][2] += 1
            register_hit(u8, kid, h_lo, h_hi)
        else:
            stats[cat][3] += 1

    def scan_text_stream(cat: str, code: bytes, start_p: int, end_i: int) -> None:
        p = start_p
        while p < end_i:
            cmd = code[p]
            p += 1
            if cmd == 0xFF:
                q = p
                while q < end_i and code[q] != 0x00:
                    q += 1
                seg = code[p:q]
                tail32 = code[q : q + 32].ljust(32, b"\x00")
                lookup(cat, seg, tail32)
                p = q + 1 if q < end_i else end_i
            elif cmd in (0x00, 0x02, 0x03, 0x05, 0x06):
                pass
            elif cmd in (0x04, 0x07, 0x09):
                p += 1
            elif cmd in (0x01, 0x08, 0x0A):
                p += 4
            elif cmd == 0x13:
                q = p
                while q < end_i and code[q] != 0x00 and (q - p) < 28:
                    q += 1
                p = q + 1 if q < end_i and code[q] == 0x00 else q
            else:
                parse_errors[cat] += 1
                break

    with (raw_dir / "ISF").open("rb") as f_isf:
        for sname, off, sz in isf_toc:
            f_isf.seek(off)
            raw_script = f_isf.read(sz)
            code = dec.decrypt_code(raw_script)
            pos = 0
            clen = len(code)
            while pos < clen:
                op = code[pos]
                b1 = code[pos + 1]
                if b1 & 0x80:
                    ilen = ((b1 & 0x7F) << 8) | code[pos + 2]
                    hlen = 3
                else:
                    ilen = b1
                    hlen = 2
                pl = code[pos + hlen : pos + ilen]

                if op == 0x2B:
                    scan_text_stream("0x2B", code, pos + hlen + 1, pos + ilen)
                elif op == 0xD6:
                    if len(pl) >= 2 and pl[1] in (1, 2):
                        scan_text_stream("0xD6", code, pos + hlen + 2, pos + ilen)
                elif op == 0x15 and len(pl) > 18:
                    s = pl[18:].split(b"\x00", 1)[0]
                    lookup("0x15", s)
                elif op == 0x25 and len(pl) > 2:
                    s = pl[2:].split(b"\x00", 1)[0]
                    lookup("0x25", s)
                elif op == 0xF7:
                    s = pl.split(b"\x00", 1)[0]
                    lookup("0xF7", s)
                elif op == 0xE0 and len(pl) > 1:
                    s = pl[1:].split(b"\x00", 1)[0]
                    lookup("0xE0_E4", s)
                elif op == 0xE1 and len(pl) > 2:
                    s = pl[2:].split(b"\x00", 1)[0]
                    lookup("0xE0_E4", s)
                elif op in (0xE2, 0xE3) and len(pl) > 5:
                    s = pl[5:].split(b"\x00", 1)[0]
                    lookup("0xE0_E4", s)
                elif op == 0xE4 and len(pl) > 4:
                    # 0xE4: u8 page, u8 grp, u8 id, u8 pad + 3 个 NUL 终止串
                    parts = pl[4:].split(b"\x00", 3)[:3]
                    for s in parts:
                        lookup("0xE0_E4", s)
                pos += ilen

    # 额外探测常见系统窗口标题是否收录于 isf_sc.bin
    extra_titles = ["家族計画", "家族計画　～絆箱～", "家族計画 ～絆箱～", "家族計画 ～追憶～"]
    extra_title_hits = 0
    for title in extra_titles:
        u8 = title.encode("utf-8")
        kid, h_lo, h_hi = csec_key_parts(u8)
        if kid in dic.entries and u8 not in pending_decrypt:
            extra_title_hits += 1
            register_hit(u8, kid, h_lo, h_hi)

    if parse_errors["0x2B"] != 0 or parse_errors["0xD6"] != 0:
        raise RuntimeError(f"文本流状态机解析错误: {parse_errors}")

    # 多进程并行 AES-128-CFB 批量解密
    work_items = [
        (sk, h_lo, h_hi, vlen, ct)
        for sk, (h_lo, h_hi, vlen, ct, _kid) in pending_decrypt.items()
    ]
    chunk_size = max(1, (len(work_items) + workers * 4 - 1) // (workers * 4))
    batches = [work_items[i : i + chunk_size] for i in range(0, len(work_items), chunk_size)]

    decrypted_pairs: List[Tuple[bytes, bytes]] = []
    with concurrent.futures.ProcessPoolExecutor(max_workers=workers) as ex:
        for chunk_res in ex.map(_worker_decrypt_cfb_batch, batches):
            decrypted_pairs.extend(chunk_res)

    # 严格校验 + ★(U+2605) -> ♪(U+266A) 替换 + FNV-1a 64-bit 碰撞检测
    star_replaced_entries = 0
    star_replaced_chars = 0
    bad_utf8 = 0
    literal_nl_count = 0
    ctrl_char_count = 0
    key_conflicts = 0
    final_map: Dict[bytes, bytes] = {}
    hash_to_keys: Dict[int, List[bytes]] = collections.defaultdict(list)

    for key_b, val_raw in decrypted_pairs:
        try:
            key_s = key_b.decode("utf-8", errors="strict")
            val_s = val_raw.decode("utf-8", errors="strict")
        except UnicodeDecodeError:
            bad_utf8 += 1
            continue
        if "\uFFFD" in key_s or "\uFFFD" in val_s:
            bad_utf8 += 1
            continue
        if "\\n" in val_s or "\n" in val_s or "\r" in val_s:
            literal_nl_count += 1
            continue
        if any(ord(c) < 0x20 or ord(c) == 0x7F for c in val_s):
            ctrl_char_count += 1
            continue

        if "\u2605" in val_s:
            cnt = val_s.count("\u2605")
            star_replaced_entries += 1
            star_replaced_chars += cnt
            val_s = val_s.replace("\u2605", "\u266A")

        val_b = val_s.encode("utf-8")
        if len(key_b) > 0xFFFF or len(val_b) > 0xFFFF:
            raise ValueError(f"单条键值超 u16 范围: key={len(key_b)}, val={len(val_b)}")
        if key_b in final_map:
            if final_map[key_b] != val_b:
                key_conflicts += 1
            continue
        final_map[key_b] = val_b
        hash_to_keys[fnv1a_64(key_b)].append(key_b)

    hash_collisions = sum(1 for ks in hash_to_keys.values() if len(ks) > 1)
    if any([bad_utf8, literal_nl_count, ctrl_char_count, key_conflicts, hash_collisions]):
        raise RuntimeError(
            f"i18n 强校验失败: bad_utf8={bad_utf8}, literal_nl={literal_nl_count}, "
            f"ctrl={ctrl_char_count}, key_conflicts={key_conflicts}, hash_collisions={hash_collisions}"
        )

    # 按 (key_hash_u64 升序, key_utf8 字典序) 严格排序并写出 KZTX0001
    sorted_items = sorted(
        ((fnv1a_64(k), k, v) for k, v in final_map.items()),
        key=lambda x: (x[0], x[1]),
    )
    entry_count = len(sorted_items)
    idx_buf = bytearray(16 + entry_count * 20)
    struct.pack_into("<8sII", idx_buf, 0, b"KZTX0001", entry_count, 0)
    pool_buf = bytearray()

    for i, (kh, kb, vb) in enumerate(sorted_items):
        k_off = len(pool_buf)
        pool_buf.extend(kb)
        v_off = len(pool_buf)
        pool_buf.extend(vb)
        struct.pack_into("<QIHIH", idx_buf, 16 + i * 20, kh, k_off, len(kb), v_off, len(vb))

    patch_dir = out_dir / "patch"
    patch_dir.mkdir(parents=True, exist_ok=True)
    idx_path = patch_dir / "i18n_zh.idx"
    with idx_path.open("wb") as f:
        f.write(idx_buf)
        f.write(pool_buf)

    # 立即回读二进制文件做 100% 结构、有序性与二分查找校验
    verify_kztx0001(idx_path, sorted_items)

    elapsed = time.time() - t0
    ctx_key_count = sum(1 for _, k, _ in sorted_items if b"//" in k)
    plain_key_count = entry_count - ctx_key_count
    print(
        f"  [OK] patch/i18n_zh.idx  {idx_path.stat().st_size:,} B  entries={entry_count:,} "
        f"(ctx={ctx_key_count:,}, plain={plain_key_count:,})  "
        f"star->note={star_replaced_entries}条/{star_replaced_chars}字  elapsed={elapsed:.2f}s"
    )
    for cat, (tot, hctx, hpln, miss) in sorted(stats.items()):
        rate = (hctx + hpln) * 100.0 / tot if tot else 0.0
        print(f"       [{cat:7s}] tot={tot:6d} | ctx={hctx:6d} | plain={hpln:5d} | miss={miss:5d} | rate={rate:6.2f}%")

    return {
        "file_size": idx_path.stat().st_size,
        "pool_size": len(pool_buf),
        "isf_sc_records": dic.total_records,
        "isf_sc_unique_keys": len(dic.entries),
        "hit_isf_sc_unique_keys": len(hit_kids),
        "entry_count": entry_count,
        "ctx_key_count": ctx_key_count,
        "plain_key_count": plain_key_count,
        "plain_fallback_extra": plain_fallback_extra,
        "extra_title_hits": extra_title_hits,
        "star_replaced_entries": star_replaced_entries,
        "star_replaced_chars": star_replaced_chars,
        "bad_utf8": bad_utf8,
        "literal_nl_count": literal_nl_count,
        "ctrl_char_count": ctrl_char_count,
        "key_conflicts": key_conflicts,
        "hash_collisions": hash_collisions,
        "parse_errors": parse_errors,
        "category_stats": {
            cat: {"total": tot, "ctx_hit": hctx, "plain_hit": hpln, "miss": miss}
            for cat, (tot, hctx, hpln, miss) in sorted(stats.items())
        },
        "elapsed_sec": round(elapsed, 2),
    }


def verify_kztx0001(idx_path: Path, expected_sorted: List[Tuple[int, bytes, bytes]]) -> None:
    """回读 KZTX0001 文件并做全量结构与二分查找校验"""
    raw = idx_path.read_bytes()
    magic, cnt, reserved = struct.unpack_from("<8sII", raw, 0)
    if magic != b"KZTX0001" or reserved != 0 or cnt != len(expected_sorted):
        raise AssertionError(f"KZTX0001 头部异常: magic={magic!r}, cnt={cnt}, reserved={reserved}")
    pool_start = 16 + cnt * 20
    pool = memoryview(raw)[pool_start:]
    prev_pair = None
    for i in range(cnt):
        kh, ko, kl, vo, vl = struct.unpack_from("<QIHIH", raw, 16 + i * 20)
        kb = bytes(pool[ko : ko + kl])
        vb = bytes(pool[vo : vo + vl])
        cur_pair = (kh, kb)
        if prev_pair is not None and cur_pair <= prev_pair:
            raise AssertionError(f"KZTX0001 排序违反严格递增 @ index {i}")
        prev_pair = cur_pair
        ekh, ekb, evb = expected_sorted[i]
        if kh != ekh or kb != ekb or vb != evb:
            raise AssertionError(f"KZTX0001 内容回读不匹配 @ index {i}")
        # 校验 UTF-8 与零星号残留
        vs = vb.decode("utf-8", errors="strict")
        if "\u2605" in vs:
            raise AssertionError(f"KZTX0001 仍残留 U+2605 ★ @ index {i}")


# ==============================================================================
# 任务 3：构建 patch/lang_zh/ 与 patch/lang_jp/ 并多线程 GGD 解码验证
# ==============================================================================
def build_lang_patches(raw_dir: Path, out_dir: Path, workers: int) -> dict:
    print("[Step 3/5] 提取双语净版图像覆写包 (patch/lang_zh/ & patch/lang_jp/) 并全量解码校验...")
    lang_zh_dir = out_dir / "patch" / "lang_zh"
    lang_jp_dir = out_dir / "patch" / "lang_jp"
    for d in (lang_zh_dir, lang_jp_dir):
        if d.exists():
            shutil.rmtree(d)
        d.mkdir(parents=True, exist_ok=True)

    backup_ggd_path = raw_dir / "补丁" / "原版备份" / "GGD"
    ggd2_path = raw_dir / "GGD2"
    ggd_sc_dir = raw_dir / "ggd_sc"

    # 从只读源提取
    backup_wanted = set(JP_STAFF_FROM_BACKUP_GGD) | set(JP_UI_FROM_BACKUP_GGD)
    backup_data = extract_sm2mpx10_map(backup_ggd_path, backup_wanted)
    ggd2_data = extract_sm2mpx10_map(ggd2_path, set(JP_STAFF_FROM_GGD2))
    ggd_sc_files = sorted(ggd_sc_dir.iterdir(), key=lambda p: p.name.lower())
    if len(ggd_sc_files) != 30:
        raise RuntimeError(f"ggd_sc 文件数异常: {len(ggd_sc_files)} != 30")

    zh_sources: Dict[str, str] = {}
    jp_sources: Dict[str, str] = {}

    def write_unique(dst_dir: Path, registry: Dict[str, str], stem_raw: str, payload: bytes, src_label: str) -> None:
        out_name = stem_raw.lower() + ".ggd"
        if out_name in registry:
            raise RuntimeError(f"{dst_dir.name} 存在文件名冲突: {out_name} ({registry[out_name]} vs {src_label})")
        registry[out_name] = src_label
        (dst_dir / out_name).write_bytes(payload)

    # 1. lang_zh/: 30 ggd_sc + 14 backup_GGD Staff + 10 GGD2 Staff = 54
    for p in ggd_sc_files:
        write_unique(lang_zh_dir, zh_sources, p.stem, p.read_bytes(), f"ggd_sc/{p.name}")
    for name in JP_STAFF_FROM_BACKUP_GGD:
        stem = Path(name).stem
        write_unique(lang_zh_dir, zh_sources, stem, backup_data[name], f"补丁/原版备份/GGD:{name}")
    for name in JP_STAFF_FROM_GGD2:
        stem = Path(name).stem
        write_unique(lang_zh_dir, zh_sources, stem, ggd2_data[name], f"GGD2:{name}")

    # 2. lang_jp/: 29 backup_GGD UI + 14 backup_GGD Staff + 10 GGD2 Staff = 53
    for name in JP_UI_FROM_BACKUP_GGD:
        stem = Path(name).stem
        write_unique(lang_jp_dir, jp_sources, stem, backup_data[name], f"补丁/原版备份/GGD:{name}")
    for name in JP_STAFF_FROM_BACKUP_GGD:
        stem = Path(name).stem
        write_unique(lang_jp_dir, jp_sources, stem, backup_data[name], f"补丁/原版备份/GGD:{name}")
    for name in JP_STAFF_FROM_GGD2:
        stem = Path(name).stem
        write_unique(lang_jp_dir, jp_sources, stem, ggd2_data[name], f"GGD2:{name}")

    # 并行全量解码验证 (54 + 53 = 107 张)
    zh_paths = [str(p) for p in sorted(lang_zh_dir.iterdir())]
    jp_paths = [str(p) for p in sorted(lang_jp_dir.iterdir())]

    with concurrent.futures.ProcessPoolExecutor(max_workers=workers) as ex:
        zh_metas = list(ex.map(decode_ggd_verify, zh_paths))
        jp_metas = list(ex.map(decode_ggd_verify, jp_paths))

    for m in zh_metas:
        m["source"] = zh_sources[m["name"]]
    for m in jp_metas:
        m["source"] = jp_sources[m["name"]]

    zh_fake_alpha = [m["name"] for m in zh_metas if m["fake_alpha_guard"]]
    jp_fake_alpha = [m["name"] for m in jp_metas if m["fake_alpha_guard"]]

    print(
        f"  [OK] patch/lang_zh/  {len(zh_metas)} 张 ({sum(m['size'] for m in zh_metas):,} B)  "
        f"100% 无损解码  假Alpha守卫={len(zh_fake_alpha)} ({', '.join(zh_fake_alpha)})"
    )
    print(
        f"  [OK] patch/lang_jp/  {len(jp_metas)} 张 ({sum(m['size'] for m in jp_metas):,} B)  "
        f"100% 无损解码  假Alpha守卫={len(jp_fake_alpha)}"
    )

    return {
        "lang_zh": {
            "count": len(zh_metas),
            "total_bytes": sum(m["size"] for m in zh_metas),
            "fake_alpha_files": zh_fake_alpha,
            "files": zh_metas,
        },
        "lang_jp": {
            "count": len(jp_metas),
            "total_bytes": sum(m["size"] for m in jp_metas),
            "fake_alpha_files": jp_fake_alpha,
            "files": jp_metas,
        },
    }


# ==============================================================================
# 任务 4：movie/ 3 个 .MPG 并行转码为 Godot 4.3 原生 .ogv + ffprobe 核验
# ==============================================================================
def ffprobe_json(path: Path) -> dict:
    cmd = [
        "ffprobe", "-v", "error", "-print_format", "json",
        "-show_format", "-show_streams", str(path),
    ]
    out = subprocess.check_output(cmd, stderr=subprocess.STDOUT)
    return json.loads(out.decode("utf-8"))


def parse_frac(frac: str) -> float:
    if not frac or frac == "0/0":
        return 0.0
    if "/" in frac:
        a, b = frac.split("/", 1)
        return float(a) / float(b) if float(b) != 0 else 0.0
    return float(frac)


def build_movies(raw_dir: Path, out_dir: Path) -> dict:
    print("[Step 4/5] 并行转码 3 个 .MPG -> movie/*.ogv (Theora+Vorbis) 并用 ffprobe 核验...")
    t0 = time.time()
    movie_dir = out_dir / "movie"
    movie_dir.mkdir(parents=True, exist_ok=True)

    def _transcode_one(item: Tuple[str, str]) -> dict:
        src_name, dst_name = item
        src = raw_dir / src_name
        dst = movie_dir / dst_name
        src_info = ffprobe_json(src)
        src_v = next(s for s in src_info["streams"] if s["codec_type"] == "video")
        src_dur = float(src_info["format"]["duration"])
        src_fps = parse_frac(src_v.get("avg_frame_rate", "30/1"))
        target_fps = min(src_fps if src_fps > 0 else 30.0, 30.0)
        fps_str = str(int(round(target_fps))) if abs(target_fps - round(target_fps)) < 0.01 else f"{target_fps:.3f}"

        cmd = [
            "ffmpeg", "-y", "-v", "error",
            "-i", str(src),
            "-map", "0:v:0", "-map", "0:a:0?",
            "-r", fps_str,
            "-vf", "format=yuv420p",
            "-c:v", "libtheora", "-qscale:v", "7",
            "-c:a", "libvorbis", "-qscale:a", "5",
            str(dst),
        ]
        subprocess.run(cmd, check=True)

        dst_info = ffprobe_json(dst)
        v_streams = [s for s in dst_info["streams"] if s["codec_type"] == "video"]
        a_streams = [s for s in dst_info["streams"] if s["codec_type"] == "audio"]
        if not v_streams or not a_streams:
            raise RuntimeError(f"{dst_name} 缺失视频或音频流！")
        dv = v_streams[0]
        da = a_streams[0]
        if dv["codec_name"] != "theora" or da["codec_name"] != "vorbis":
            raise RuntimeError(f"{dst_name} 编码不符合 Godot 4.3 规范: v={dv['codec_name']}, a={da['codec_name']}")
        if dv["width"] != src_v["width"] or dv["height"] != src_v["height"]:
            raise RuntimeError(f"{dst_name} 分辨率漂移: {dv['width']}x{dv['height']} != {src_v['width']}x{src_v['height']}")
        dst_dur = float(dst_info["format"]["duration"])
        if abs(dst_dur - src_dur) > 1.0:
            raise RuntimeError(f"{dst_name} 时长异常: {dst_dur:.2f}s vs {src_dur:.2f}s")

        return {
            "src_name": src_name,
            "dst_name": dst_name,
            "src_size": src.stat().st_size,
            "dst_size": dst.stat().st_size,
            "width": dv["width"],
            "height": dv["height"],
            "pix_fmt": dv.get("pix_fmt", ""),
            "v_codec": dv["codec_name"],
            "v_fps": dv.get("avg_frame_rate", ""),
            "a_codec": da["codec_name"],
            "a_sample_rate": int(da.get("sample_rate", 0)),
            "a_channels": int(da.get("channels", 0)),
            "src_duration": round(src_dur, 3),
            "dst_duration": round(dst_dur, 3),
            "bit_rate": int(dst_info["format"].get("bit_rate", 0)),
        }

    results = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as ex:
        for r in ex.map(_transcode_one, MOVIES):
            results.append(r)
            print(
                f"  [OK] movie/{r['dst_name']:12s}  {r['dst_size']:>10,} B  "
                f"{r['width']}x{r['height']}@{r['v_fps']} ({r['v_codec']}+{r['a_codec']})  "
                f"dur={r['dst_duration']:.2f}s (orig {r['src_duration']:.2f}s)"
            )

    return {
        "files": results,
        "total_bytes": sum(r["dst_size"] for r in results),
        "elapsed_sec": round(time.time() - t0, 2),
    }


# ==============================================================================
# 任务 5：多线程生成 manifest.sha256 + 路径大小写冲突检查
# ==============================================================================
def build_manifest(out_dir: Path, workers: int) -> dict:
    print("[Step 5/5] 多线程生成 manifest.sha256 并执行 APFS 大小写冲突校验...")
    manifest_path = out_dir / "manifest.sha256"
    all_files: List[Tuple[str, Path]] = []
    seen_lower: Dict[str, str] = {}

    for root, dirs, files in os.walk(out_dir):
        dirs.sort()
        files.sort()
        for fn in files:
            p = Path(root) / fn
            if p == manifest_path:
                continue
            rel = p.relative_to(out_dir).as_posix()
            low = rel.lower()
            if low in seen_lower:
                raise RuntimeError(f"发现大小写路径冲突: {seen_lower[low]} vs {rel}")
            seen_lower[low] = rel
            all_files.append((rel, p))

    all_files.sort(key=lambda x: x[0])

    def _hash_one(item: Tuple[str, Path]) -> Tuple[str, str, int]:
        rel, p = item
        return rel, sha256_file(p), p.stat().st_size

    rows = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as ex:
        for rel, digest, sz in ex.map(_hash_one, all_files):
            rows.append((rel, digest, sz))

    lines = [f"{digest}  {rel}\n" for rel, digest, _ in rows]
    manifest_path.write_text("".join(lines), encoding="utf-8", newline="\n")

    total_bytes = sum(sz for _, _, sz in rows) + manifest_path.stat().st_size
    print(f"  [OK] manifest.sha256  记录={len(rows)} 文件  BYOA总大小={total_bytes:,} B ({total_bytes / (1024*1024):.2f} MiB)")
    return {
        "file_count": len(rows),
        "manifest_size": manifest_path.stat().st_size,
        "byoa_total_bytes": total_bytes,
    }


# ==============================================================================
# 主入口
# ==============================================================================
def main() -> None:
    parser = argparse.ArgumentParser(description="《家族计画 ～追忆～》离线 BYOA 资产构建器")
    parser.add_argument("--raw-dir", type=Path, default=DEFAULT_RAW_DIR, help="只读原盘目录")
    parser.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR, help="BYOA 输出目录")
    parser.add_argument("--summary-json", type=Path, default=DEFAULT_SUMMARY_JSON, help="构建汇总 JSON 输出路径")
    parser.add_argument("--workers", type=int, default=min(8, os.cpu_count() or 4), help="并行工作线程/进程数")
    args = parser.parse_args()

    if not args.raw_dir.is_dir():
        raise FileNotFoundError(f"原盘目录不存在: {args.raw_dir}")
    args.out_dir.mkdir(parents=True, exist_ok=True)
    args.summary_json.parent.mkdir(parents=True, exist_ok=True)

    t_all = time.time()
    summary = {
        "raw_dir": str(args.raw_dir),
        "out_dir": str(args.out_dir),
        "workers": args.workers,
        "archive": build_archives(args.raw_dir, args.out_dir, args.workers),
        "i18n": build_i18n_index(args.raw_dir, args.out_dir, args.workers),
        "lang_patches": build_lang_patches(args.raw_dir, args.out_dir, args.workers),
        "movies": build_movies(args.raw_dir, args.out_dir),
    }
    summary["manifest"] = build_manifest(args.out_dir, args.workers)
    summary["total_elapsed_sec"] = round(time.time() - t_all, 2)

    args.summary_json.write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"\n[DONE] BYOA 资产构建与 100% 校验全部通过！总耗时: {summary['total_elapsed_sec']:.2f}s")
    print(f"       汇总 JSON: {args.summary_json}")


if __name__ == "__main__":
    main()
