#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
《家族计画 ～追忆～》Godot 4.3 + Rust GDExtension TrollStore iOS 打包与验收工具

子命令：
1. export-pck : 调用本地 Godot 4.3 导出纯净 iOS .pck
2. package    : 将 .pck 合入 .app 目录或 Shell.zip，可选执行 ldid 签名、过滤垃圾、写 0o755 权限并生成 .ipa / Shell.zip / ipa_report.json
3. verify-ipa : 独立校验 .ipa（Mach-O arm64、0o755、gdext_rust_init、三大合法 TrollStore 权限、零毒权限、文件共享双开、零 .import 污染）
"""

from __future__ import annotations

import argparse
import json
import os
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

REQUIRED_ENTITLEMENTS = [
    "get-task-allow",
    "com.apple.developer.kernel.increased-memory-limit",
    "com.apple.developer.kernel.extended-virtual-addressing",
]
FORBIDDEN_ENTITLEMENTS = [
    "platform-application",
    "com.apple.private.security.no-container",
    "com.apple.private.security.container-required",
]
JUNK_NAMES = {".DS_Store", "Thumbs.db", "__MACOSX"}


def _is_junk(rel_posix: str) -> bool:
    parts = [p for p in rel_posix.split("/") if p]
    for p in parts:
        if p in JUNK_NAMES or p.endswith(".import"):
            return True
    return False


def _is_macho_arm64(data: bytes) -> tuple[bool, str]:
    if len(data) < 16:
        return False, "file too small"
    magic = struct.unpack("<I", data[:4])[0]
    if magic == 0xFEEDFACF:  # MH_MAGIC_64 (LE)
        cputype = struct.unpack("<I", data[4:8])[0]
        if cputype == 0x0100000C:  # CPU_TYPE_ARM64
            return True, "Mach-O 64-bit arm64"
        return False, f"Mach-O 64-bit unexpected cputype=0x{cputype:X}"
    if magic in (0xBEBAFECA, 0xCAFEBABE):  # FAT binary
        nfat = struct.unpack(">I", data[4:8])[0]
        arches = []
        for i in range(min(nfat, 16)):
            off = 8 + i * 20
            if off + 20 <= len(data):
                ct = struct.unpack(">I", data[off : off + 4])[0]
                arches.append(hex(ct))
                if ct == 0x0100000C:
                    return True, f"Fat Mach-O containing arm64 ({arches})"
        return False, f"Fat Mach-O without arm64 ({arches})"
    return False, f"Unknown binary magic=0x{magic:08X}"


def _find_app_dir(root: Path) -> Path:
    if root.is_dir() and root.name.endswith(".app"):
        return root
    for p in sorted(root.rglob("*.app")):
        if p.is_dir() and (p / "Info.plist").is_file():
            return p
    raise FileNotFoundError(f"未找到有效 .app 目录: {root}")


def _zip_directory(src_dir: Path, out_zip: Path, prefix_in_zip: str, exec_names: set[str]) -> None:
    out_zip.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for cur, dirs, files in os.walk(src_dir):
            dirs[:] = sorted(d for d in dirs if d not in JUNK_NAMES)
            cur_p = Path(cur)
            for fn in sorted(files):
                fp = cur_p / fn
                rel = fp.relative_to(src_dir).as_posix()
                if _is_junk(rel):
                    continue
                arcname = f"{prefix_in_zip}/{rel}" if prefix_in_zip else rel
                st = fp.lstat()
                zi = zipfile.ZipInfo(arcname)
                zi.compress_type = zipfile.ZIP_DEFLATED
                zi.create_system = 3  # UNIX
                if fp.is_symlink():
                    zi.external_attr = (0o120777 << 16)
                    zf.writestr(zi, os.readlink(fp))
                else:
                    is_exec = (rel in exec_names) or fn.endswith(".dylib") or bool(st.st_mode & 0o111)
                    mode = 0o100755 if is_exec else 0o100644
                    zi.external_attr = mode << 16
                    with fp.open("rb") as f:
                        zf.writestr(zi, f.read())


def _verify_ipa_file(ipa_path: Path, report_path: Path | None) -> tuple[bool, dict]:
    errors: list[str] = []
    report: dict = {
        "ipa": str(ipa_path),
        "size_bytes": ipa_path.stat().st_size if ipa_path.is_file() else 0,
        "status": "FAILED",
        "checks": {},
        "errors": errors,
    }
    if not ipa_path.is_file():
        errors.append(f"IPA 文件不存在: {ipa_path}")
        if report_path:
            report_path.parent.mkdir(parents=True, exist_ok=True)
            report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
        return False, report

    with zipfile.ZipFile(ipa_path, "r") as zf:
        names = zf.namelist()
        junk_found = [n for n in names if _is_junk(n)]
        report["checks"]["junk_files_count"] = len(junk_found)
        if junk_found:
            errors.append(f"[坑16] IPA 含垃圾/.import 文件: {junk_found[:10]}")

        info_candidates = [
            n for n in names if n.startswith("Payload/") and n.endswith(".app/Info.plist") and n.count("/") == 2
        ]
        if not info_candidates:
            errors.append("缺少 Payload/<App>.app/Info.plist")
        else:
            info_entry = info_candidates[0]
            app_prefix = info_entry[: -len("Info.plist")]
            plist = plistlib.loads(zf.read(info_entry))
            bundle_id = str(plist.get("CFBundleIdentifier", ""))
            exec_name = str(plist.get("CFBundleExecutable", ""))
            min_ios = str(plist.get("MinimumOSVersion", ""))
            file_sharing = bool(plist.get("UIFileSharingEnabled", False))
            in_place = bool(plist.get("LSSupportsOpeningDocumentsInPlace", False))
            report["checks"].update(
                {
                    "app_prefix": app_prefix,
                    "bundle_identifier": bundle_id,
                    "executable": exec_name,
                    "min_ios_version": min_ios,
                    "UIFileSharingEnabled": file_sharing,
                    "LSSupportsOpeningDocumentsInPlace": in_place,
                }
            )
            if not file_sharing or not in_place:
                errors.append("[坑2/28] Info.plist 必须同时开启 UIFileSharingEnabled 与 LSSupportsOpeningDocumentsInPlace")

            pck_entry = f"{app_prefix}{exec_name}.pck"
            has_pck = pck_entry in names
            report["checks"]["has_matching_pck"] = has_pck
            if not has_pck:
                errors.append(f"[坑3] 缺少与可执行文件同名的 PCK: {pck_entry}")
            else:
                report["checks"]["pck_size_bytes"] = zf.getinfo(pck_entry).file_size

            exec_entry = f"{app_prefix}{exec_name}"
            if exec_entry not in names:
                errors.append(f"缺少可执行文件: {exec_entry}")
            else:
                zinfo = zf.getinfo(exec_entry)
                unix_mode = (zinfo.external_attr >> 16) & 0o777
                report["checks"]["exec_unix_mode"] = oct(unix_mode)
                if (unix_mode & 0o111) != 0o111:
                    errors.append(f"[坑3] 可执行文件缺少 0o755 可执行权限位，当前 {oct(unix_mode)}")

                exec_bytes = zf.read(exec_entry)
                ok_arch, arch_msg = _is_macho_arm64(exec_bytes)
                report["checks"]["macho_arch"] = arch_msg
                if not ok_arch:
                    errors.append(f"可执行文件非 arm64 Mach-O: {arch_msg}")

                has_gdext_sym = b"gdext_rust_init" in exec_bytes
                report["checks"]["gdext_rust_init"] = has_gdext_sym
                if not has_gdext_sym:
                    errors.append("[坑27] 可执行文件未找到 gdext_rust_init 符号（可能被 -dead_strip 剥离）")

                ent_found = {k: (k.encode("ascii") in exec_bytes) for k in REQUIRED_ENTITLEMENTS}
                bad_found = {k: (k.encode("ascii") in exec_bytes) for k in FORBIDDEN_ENTITLEMENTS}
                report["checks"]["required_entitlements"] = ent_found
                report["checks"]["forbidden_entitlements"] = bad_found
                missing_ent = [k for k, v in ent_found.items() if not v]
                present_bad = [k for k, v in bad_found.items() if v]
                if missing_ent:
                    errors.append(f"[坑2] 缺少 TrollStore 必需权限: {missing_ent}")
                if present_bad:
                    errors.append(f"[坑2] 检出禁止的毒权限: {present_bad}")

    report["status"] = "PASSED" if not errors else "FAILED"
    if report_path:
        report_path.parent.mkdir(parents=True, exist_ok=True)
        report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    return not errors, report


def cmd_export_pck(args: argparse.Namespace) -> int:
    godot = Path(args.godot).resolve()
    proj = Path(args.project).resolve()
    out_pck = Path(args.output).resolve()
    out_pck.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        str(godot),
        "--headless",
        "--path",
        str(proj),
        "--export-pack",
        args.preset,
        str(out_pck),
    ]
    print("[INFO] Running:", " ".join(cmd))
    proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if proc.stdout:
        print(proc.stdout[-2000:])
    if proc.stderr:
        print(proc.stderr[-2000:], file=sys.stderr)
    if proc.returncode != 0 or not out_pck.is_file() or out_pck.stat().st_size < 1024:
        print(f"[FAIL] 导出 PCK 失败 (rc={proc.returncode}, file={out_pck})")
        return 1
    print(f"[PASS] PCK 导出成功: {out_pck} ({out_pck.stat().st_size} bytes)")
    return 0


def cmd_package(args: argparse.Namespace) -> int:
    pck_path = Path(args.pck).resolve()
    out_ipa = Path(args.output).resolve()
    if not pck_path.is_file():
        print(f"[FAIL] PCK 不存在: {pck_path}")
        return 1

    with tempfile.TemporaryDirectory(prefix="kazoku_ipa_") as tmp:
        tmp_dir = Path(tmp)
        work_app: Path
        if args.app_dir:
            src_app = _find_app_dir(Path(args.app_dir).resolve())
            work_app = tmp_dir / src_app.name
            shutil.copytree(src_app, work_app, symlinks=True)
        elif args.app_shell:
            shell_zip = Path(args.app_shell).resolve()
            if not shell_zip.is_file():
                print(f"[FAIL] Shell.zip 不存在: {shell_zip}")
                return 1
            with zipfile.ZipFile(shell_zip, "r") as zf:
                zf.extractall(tmp_dir)
            work_app = _find_app_dir(tmp_dir)
        else:
            print("[FAIL] 必须提供 --app-dir 或 --app-shell 之一")
            return 1

        # 读取 Info.plist 获取真实 CFBundleExecutable
        plist = plistlib.loads((work_app / "Info.plist").read_bytes())
        exec_name = str(plist["CFBundleExecutable"])
        exec_file = work_app / exec_name
        if not exec_file.is_file():
            print(f"[FAIL] .app 中缺少主可执行文件: {exec_file}")
            return 1

        # 清理 .app 内任何垃圾/.import 文件（防坑 16）
        for cur, dirs, files in os.walk(work_app, topdown=False):
            cur_p = Path(cur)
            for fn in files:
                fp = cur_p / fn
                if _is_junk(fp.relative_to(work_app).as_posix()):
                    fp.unlink(missing_ok=True)
            for dn in dirs:
                dp = cur_p / dn
                if dn in JUNK_NAMES:
                    shutil.rmtree(dp, ignore_errors=True)

        # 写入同名 <CFBundleExecutable>.pck（防坑 3）
        target_pck = work_app / f"{exec_name}.pck"
        shutil.copy2(pck_path, target_pck)

        # 可选同步反写工作区母包目录（防坑 24）
        if args.sync_app_dir:
            sync_app = Path(args.sync_app_dir).resolve()
            if sync_app.is_dir():
                shutil.copy2(pck_path, sync_app / f"{exec_name}.pck")

        # 可选执行 ldid 注入 TrollStore 三大权限
        if args.ldid and args.entitlements:
            ldid_bin = args.ldid
            ent_path = Path(args.entitlements).resolve()
            cmd = [str(ldid_bin), f"-S{ent_path}", str(exec_file)]
            print("[INFO] Signing via ldid:", " ".join(cmd))
            proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
            if proc.returncode != 0:
                print(f"[FAIL] ldid 签名失败: {proc.stdout}\n{proc.stderr}", file=sys.stderr)
                return 1

        # 输出 Shell.zip（含已签名壳包，供后续 Windows 3 秒热打包）
        if args.out_shell:
            out_shell = Path(args.out_shell).resolve()
            _zip_directory(work_app, out_shell, work_app.name, {exec_name})
            print(f"[PASS] Shell.zip 已生成: {out_shell} ({out_shell.stat().st_size} bytes)")

        # 输出最终 TrollStore .ipa（Payload/<App>.app/...）
        _zip_directory(work_app, out_ipa, f"Payload/{work_app.name}", {exec_name})
        print(f"[PASS] IPA 已生成: {out_ipa} ({out_ipa.stat().st_size} bytes)")

    report_path = Path(args.report).resolve() if args.report else None
    ok, report = _verify_ipa_file(out_ipa, report_path)
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if ok else 1


def cmd_verify_ipa(args: argparse.Namespace) -> int:
    ipa_path = Path(args.ipa).resolve()
    report_path = Path(args.report).resolve() if args.report else None
    ok, report = _verify_ipa_file(ipa_path, report_path)
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if ok else 1


def main() -> int:
    parser = argparse.ArgumentParser(description="《家族计画 ～追忆～》TrollStore iOS 打包与验收工具")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_exp = sub.add_parser("export-pck", help="导出 iOS .pck")
    p_exp.add_argument("--godot", required=True)
    p_exp.add_argument("--project", default="project")
    p_exp.add_argument("--preset", default="iOS")
    p_exp.add_argument("--output", required=True)

    p_pkg = sub.add_parser("package", help="合成并签名 TrollStore .ipa")
    p_pkg.add_argument("--app-dir", default="")
    p_pkg.add_argument("--app-shell", default="")
    p_pkg.add_argument("--pck", required=True)
    p_pkg.add_argument("--output", required=True)
    p_pkg.add_argument("--out-shell", default="")
    p_pkg.add_argument("--sync-app-dir", default="")
    p_pkg.add_argument("--ldid", default="")
    p_pkg.add_argument("--entitlements", default="")
    p_pkg.add_argument("--report", default="reports/ipa_report.json")

    p_ver = sub.add_parser("verify-ipa", help="校验 TrollStore .ipa 完整性与权限")
    p_ver.add_argument("--ipa", required=True)
    p_ver.add_argument("--report", default="reports/ipa_report.json")

    ns = parser.parse_args()
    if ns.cmd == "export-pck":
        return cmd_export_pck(ns)
    if ns.cmd == "package":
        return cmd_package(ns)
    return cmd_verify_ipa(ns)


if __name__ == "__main__":
    sys.exit(main())
