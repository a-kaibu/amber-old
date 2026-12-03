# Amber PoC の対応命令

一覧は本 PoC が検査する符号化。オペランドの別レジスターや同じ命令の別符号化は、一覧で認めた範囲でのみ使える。命令のモデルは対象ごとのデコーダーと義務生成に共通する。

## x86-64 Linux

- 即値の `mov edi`、`mov esi`、`mov eax` はそれぞれ `bf`、`be`、`b8` にリトルエンディアンの imm32 が続く。32ビット書込みは上位32ビットをゼロにする。
- `jz`、`jnz` は `74`、`75` と符号付き rel8。SSE2 行処理には `jb` の `72` と `jmp` の `eb` が加わる。Up ストリームの near 分岐は `0f 84`、`0f 85`、`0f 87`、`0f 82`、`e9` とリトルエンディアンの rel32。`call` は `e8 rel32`。すべての変位の基準は直後の命令。
- `movzx` はバイトをゼロ拡張し、`al` のモデルは他のビットが既知の経路を要求する。比較・分岐には ZF と符号なし大小の条件を使う。フラグが未定義の経路は拒否する。
- `movdqu` の16バイト領域にはアラインメントを要求しない。`paddb` と `psubb` は各レーンを独立した mod 256 で計算する。スタック、入力、出力、状態の各領域は契約で分離する。

| 命令の表記 | バイト列 |
| --- | --- |
| `mov rax, rdi` | `48 89 f8` |
| `mov rdi, rax` | `48 89 c7` |
| `add rax, rsi` | `48 01 f0` |
| `sub rax, rsi` | `48 29 f0` |
| `test rdx, rdx` | `48 85 d2` |
| `test rcx, rcx` | `48 85 c9` |
| `inc rsi` | `48 ff c6` |
| `inc rdi` | `48 ff c7` |
| `inc rdx` | `48 ff c2` |
| `dec rdx` | `48 ff ca` |
| `dec rcx` | `48 ff c9` |
| `movzx eax, byte [rsi]` | `0f b6 06` |
| `mov byte [rdi], al` | `88 07` |
| `add al, byte [rdx]` | `02 02` |
| `push rcx` | `51` |
| `push rdx` | `52` |
| `push rsi` | `56` |
| `push rdi` | `57` |
| `pop rcx` | `59` |
| `pop rdx` | `5a` |
| `pop rsi` | `5e` |
| `pop rdi` | `5f` |
| `ret` | `c3` |
| `syscall` | `0f 05` |
| `nop` | `90` |

### Up ストリームで追加した符号化

| 命令の表記 | バイト列 |
| --- | --- |
| `mov eax, esi` | `89 f0` |
| `dec eax` | `ff c8` |
| `cmp eax, 63` | `83 f8 3f` |
| `mov esi, esi` | `89 f6` |
| `mov rax, rdx` | `48 89 d0` |
| `mul rsi` | `48 f7 e6` |
| `mov qword [rdi], rax` | `48 89 07` |
| `mov qword [rdi + 16], rsi` | `48 89 77 10` |
| `xor eax, eax` | `31 c0` |
| `mov qword [rdi + 8], rax` | `48 89 47 08` |
| `mov qword [rdi + 24], rax` | `48 89 47 18` |
| `mov qword [rdi + 32], rax` | `48 89 47 20` |
| `mov qword [rdi + 40], rax` | `48 89 47 28` |
| `mov qword [rdi + 48], rax` | `48 89 47 30` |
| `mov qword [rdi + 56], rax` | `48 89 47 38` |
| `mov qword [rdi + 64], rax` | `48 89 47 40` |
| `mov qword [rdi + 72], rax` | `48 89 47 48` |
| `mov qword [rdi + 80], rax` | `48 89 47 50` |
| `movzx eax, byte [rdi + 16]` | `0f b6 47 10` |
| `mov qword [rdi + 16], rax` | `48 89 47 10` |
| `cmp byte [rdi + 18], 0` | `80 7f 12 00` |
| `cmp edx, 64` | `83 fa 40` |
| `cmp r8d, 64` | `41 83 f8 40` |
| `push rbx` | `53` |
| `push r12` | `41 54` |
| `push r13` | `41 55` |
| `push r14` | `41 56` |
| `push r15` | `41 57` |
| `sub rsp, 16` | `48 83 ec 10` |
| `mov r12, rdi` | `49 89 fc` |
| `mov r13, rsi` | `49 89 f5` |
| `mov r14, rcx` | `49 89 ce` |
| `mov r15d, edx` | `41 89 d7` |
| `mov dword [rsp], r8d` | `44 89 04 24` |
| `mov dword [rsp + 4], r9d` | `44 89 4c 24 04` |
| `xor ebx, ebx` | `31 db` |
| `cmp ebx, r15d` | `44 39 fb` |
| `mov rax, qword [r12 + 8]` | `49 8b 44 24 08` |
| `cmp rax, qword [r12]` | `49 3b 04 24` |
| `cmp ebx, dword [rsp]` | `3b 1c 24` |
| `lea rdi, [r14 + rbx]` | `49 8d 3c 1e` |
| `lea rsi, [r13 + rbx]` | `49 8d 74 1d 00` |
| `movzx edx, byte [r12 + 17]` | `41 0f b6 54 24 11` |
| `lea rdx, [r12 + rdx + 24]` | `49 8d 54 14 18` |
| `mov ecx, 1` | `b9 01 00 00 00` |
| `inc qword [r12 + 8]` | `49 ff 44 24 08` |
| `movzx eax, byte [r12 + 17]` | `41 0f b6 44 24 11` |
| `inc eax` | `ff c0` |
| `cmp al, byte [r12 + 16]` | `41 3a 44 24 10` |
| `mov byte [r12 + 17], al` | `41 88 44 24 11` |
| `inc ebx` | `ff c3` |
| `cmp dword [rsp + 4], 0` | `83 7c 24 04 00` |
| `cmp byte [r12 + 17], 0` | `41 80 7c 24 11 00` |
| `mov byte [r12 + 18], 1` | `41 c6 44 24 12 01` |
| `mov byte [r12 + 18], 2` | `41 c6 44 24 12 02` |
| `imul ebx, ebx, 65792` | `69 db 00 01 01 00` |
| `add eax, ebx` | `01 d8` |
| `add rsp, 16` | `48 83 c4 10` |
| `pop r15` | `41 5f` |
| `pop r14` | `41 5e` |
| `pop r13` | `41 5d` |
| `pop r12` | `41 5c` |
| `pop rbx` | `5b` |
| `mov byte [rdi + 18], 2` | `c6 47 12 02` |
| `mov eax, r15d` | `44 89 f8` |
| `sub eax, ebx` | `29 d8` |
| `cmp eax, 16` | `83 f8 10` |
| `mov eax, dword [rsp]` | `8b 04 24` |
| `movzx eax, byte [r12 + 16]` | `41 0f b6 44 24 10` |
| `sub eax, edx` | `29 d0` |
| `mov rax, qword [r12]` | `49 8b 04 24` |
| `sub rax, qword [r12 + 8]` | `49 2b 44 24 08` |
| `cmp rax, 16` | `48 83 f8 10` |
| `mov ecx, 16` | `b9 10 00 00 00` |
| `add qword [r12 + 8], 16` | `49 83 44 24 08 10` |
| `add eax, 16` | `83 c0 10` |
| `add ebx, 16` | `83 c3 10` |

### SSE2 行処理の符号化

| 命令の表記 | バイト列 |
| --- | --- |
| `cmp rcx, 16` | `48 83 f9 10` |
| `movdqu xmm0, [rsi]` | `f3 0f 6f 06` |
| `movdqu xmm1, [rdx]` | `f3 0f 6f 0a` |
| `paddb xmm0, xmm1` | `66 0f fc c1` |
| `psubb xmm0, xmm1` | `66 0f f8 c1` |
| `movdqu [rdi], xmm0` | `f3 0f 7f 07` |
| `add rsi, 16` | `48 83 c6 10` |
| `add rdx, 16` | `48 83 c2 10` |
| `add rdi, 16` | `48 83 c7 10` |
| `sub rcx, 16` | `48 83 e9 10` |

## core Wasm

| 分類 | opcode と即値 |
| --- | --- |
| locals | `20` get、`21` set、`22` tee と u32 LEB |
| 定数 | `41` i32、`42` i64 と符号付き LEB。P0 と行部品の i32 定数は 0〜63 |
| 比較 | `45` i32.eqz、`46` i32.eq、`4b` i32.gt_u、`51` i64.eq、`56` i64.gt_u |
| 算術 | `6a/6b/6c` i32 add/sub/mul、`72` i32.or、`7c/7d/7e/80` i64 add/sub/mul/div_u、`ad` i64.extend_i32_u |
| メモリ | `2d` load8_u、`3a` store8、`29` i64.load、`37` i64.store。align 0 と u32 LEB offset |
| 制御 | `03 40` loop、`04 40` if、`0d` br_if と u32 LEB depth、`0b` end、`0f` return、`01` nop |
| 呼出し | `10` と u32 LEB 関数インデックス |

LEB は正規符号化を要求する。結果なしブロック、固定した関数型とローカル、固定1ページのリニアメモリを検査する。アドレスの有効性はページ全体と、個別の入力・出力・workspace 領域の両方に依存する。

## 対応外の範囲

間接呼出し、再帰、任意の既存オブジェクトの取込み、一般的な命令や再配置、実行時の命令変更、WASI/Component、Wasm SIMD、AVX 系の自動検出、x86-64 Linux と core Wasm 以外の実行モデルはこの PoC の対応外。動的 ELF は内部参照が位置独立で、外部依存と再配置表を持たない構成に限定する。

- [Intel の命令リファレンス](https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html)
- [WebAssembly の命令符号化](https://webassembly.github.io/spec/core/binary/instructions.html)
