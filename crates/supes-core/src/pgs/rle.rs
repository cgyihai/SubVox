// SPDX-License-Identifier: GPL-3.0-or-later
//! PGS RLE 编码器（US 7912305 B1 专利算法）。
//!
//! PGS 位图采用逐行游程编码。每行以行结束标记（`0x00 0x00`）结尾。
//!
//! ## PGS RLE 规范
//!
//! 解码器读取字节流时：
//! 1. 读字节 `b`
//! 2. 若 `b ∈ [0x01, 0xFF]`：单像素，`color = b`
//! 3. 若 `b == 0x00`：读标志字节 `n`：
//!    - `n == 0x00`：行结束
//!    - `n ∈ [0x01, 0x3F]`：透明色短游程，`run = n`，`color = 0`（2 字节）
//!    - `n ∈ [0x40, 0x7F]`：透明色长游程，`run = ((n&0x3F)<<8)|next`，`color = 0`（3 字节）
//!    - `n ∈ [0x80, 0xBF]`：非透明色短游程，`run = n&0x3F`，`color = next`（3 字节）
//!    - `n ∈ [0xC0, 0xFF]`：非透明色长游程，`run = ((n&0x3F)<<8)|next`，`color = next_next`（4 字节）
//!
//! ## 编码策略（最短输出优先）
//!
//! - **color == 0（透明色）**：
//!   - `run ∈ [1, 63]`：`0x00 + run`（2 字节）
//!   - `run ∈ [64, 16383]`：`0x00 + 0x40|(run>>8) + (run&0xFF)`（3 字节）
//! - **color != 0 且 run <= 2**：直接输出 color 字节（每个像素一字节）
//! - **color != 0 且 run ∈ [3, 63]**：`0x00 + 0x80|run + color`（3 字节）
//! - **color != 0 且 run ∈ [64, 16383]**：`0x00 + 0xC0|(run>>8) + (run&0xFF) + color`（4 字节）
//! - **run > 16383**：拆分为多段
//! - **行末**：`0x00 0x00`
//!
//! ## 变更：（透明色判定）
//!
//! - **只把 color == 0 当透明色**，0xFF 当普通非透明色（用扩展形式编码）
//! - 透明判定规则：`if color == 0` 走透明游程，其余颜色走普通游程
//! - 0xFF 索引的透明性由调色板条目（A=0）保证，不依赖 RLE 透明游程

/// 最大游程长度（14 位，0x3FFF = 16383）。
const MAX_RUN: usize = 16383;

/// 将调色板索引位图编码为 PGS RLE 字节流。
///
/// `bitmap` 为按行优先存储的调色板索引（每个像素一字节），尺寸 `width * height`。
pub fn encode_rle(bitmap: &[u8], width: usize, height: usize) -> Vec<u8> {
    debug_assert_eq!(bitmap.len(), width * height);
    let mut output = Vec::with_capacity(bitmap.len() / 2);

    for y in 0..height {
        let row_start = y * width;
        let row = &bitmap[row_start..row_start + width];
        encode_row(&mut output, row);
        // 行结束标记
        output.push(0x00);
        output.push(0x00);
    }
    output
}

fn encode_row(output: &mut Vec<u8>, row: &[u8]) {
    let width = row.len();
    if width == 0 {
        return;
    }
    let mut x = 0;
    while x < width {
        let color = row[x];
        // 统计当前颜色游程长度，上限 MAX_RUN
        let mut run = 1usize;
        while x + run < width && row[x + run] == color && run < MAX_RUN {
            run += 1;
        }
        encode_run(output, run, color);
        x += run;
    }
}

/// 编码单个游程。
///
/// 透明色约定：只有 color == 0 使用透明游程编码（解码后产生 index 0）。
/// 0xFF 等非零索引使用非透明色扩展形式编码，透明性由调色板条目保证。
#[inline]
fn encode_run(output: &mut Vec<u8>, run: usize, color: u8) {
    debug_assert!((1..=MAX_RUN).contains(&run));

    if color == 0 {
        // 透明色（index 0）：使用透明色游程编码
        if run <= 63 {
            // 2 字节：0x00 + run
            output.push(0x00);
            output.push(run as u8);
        } else {
            // 3 字节：0x00 + 0x40|(run>>8) + (run&0xFF)
            output.push(0x00);
            output.push(0x40 | ((run >> 8) as u8 & 0x3F));
            output.push((run & 0xFF) as u8);
        }
    } else if run > 2 {
        // 非透明色，run > 2：使用扩展形式（比逐字节更短）
        if run <= 63 {
            // 3 字节：0x00 + 0x80|run + color
            output.push(0x00);
            output.push(0x80 | (run as u8));
            output.push(color);
        } else {
            // 4 字节：0x00 + 0xC0|(run>>8) + (run&0xFF) + color
            output.push(0x00);
            output.push(0xC0 | ((run >> 8) as u8 & 0x3F));
            output.push((run & 0xFF) as u8);
            output.push(color);
        }
    } else {
        // 非透明色，run <= 2：直接输出 color 字节（每个像素一字节）
        // 比 3 字节扩展形式更短（1 字节/像素 vs 3 字节固定）
        for _ in 0..run {
            output.push(color);
        }
    }
}

/// 将 PGS RLE 字节流解码为调色板索引位图（严格：任何损坏都报错）。
pub fn decode_rle(data: &[u8], width: usize, height: usize) -> Result<Vec<u8>, String> {
    let mut output = vec![0u8; width * height];
    decode_into(data, width, height, &mut output)?;
    Ok(output)
}

/// 宽容版解码：遇到损坏就停在那里，**已解出的部分原样保留**，其余为透明（0）。
///
/// 读别人产出的 SUP 时用它。一个对象的 RLE 末尾坏了几行，整张图扔掉等于
/// 那几帧字幕凭空消失；保住前面完好的部分、再把问题如实报出来，才是对的。
pub fn decode_rle_lenient(data: &[u8], width: usize, height: usize) -> (Vec<u8>, Option<String>) {
    let mut output = vec![0u8; width * height];
    let problem = decode_into(data, width, height, &mut output).err();
    (output, problem)
}

fn decode_into(data: &[u8], width: usize, height: usize, output: &mut [u8]) -> Result<(), String> {
    let mut pos = 0usize;

    for y in 0..height {
        let row_start = y * width;
        let mut x = 0usize;
        let mut broke_on_eol = false;

        while x < width {
            if pos >= data.len() {
                return Err(format!("RLE 数据不完整：行 {} 列 {} 处提前结束", y, x));
            }
            let b = data[pos];
            pos += 1;

            if b == 0x00 {
                // 扩展形式：读标志字节 n
                if pos >= data.len() {
                    return Err("RLE 数据不完整：缺少标志字节".to_string());
                }
                let n = data[pos];
                pos += 1;

                if n == 0x00 {
                    // 行结束标记
                    broke_on_eol = true;
                    break;
                }

                let (run, color) = if n <= 0x3F {
                    // 透明色短游程：run = n, color = 0
                    (n as usize, 0u8)
                } else if n <= 0x7F {
                    // 透明色长游程：run = ((n&0x3F)<<8)|next, color = 0
                    if pos >= data.len() {
                        return Err("RLE 数据不完整：透明色长游程缺少长度低字节".to_string());
                    }
                    let lo = data[pos] as usize;
                    pos += 1;
                    (((n & 0x3F) as usize) << 8 | lo, 0u8)
                } else if n <= 0xBF {
                    // 非透明色短游程：run = n&0x3F, color = next
                    if pos >= data.len() {
                        return Err("RLE 数据不完整：非透明色短游程缺少颜色字节".to_string());
                    }
                    let color = data[pos];
                    pos += 1;
                    ((n & 0x3F) as usize, color)
                } else {
                    // 非透明色长游程：run = ((n&0x3F)<<8)|next, color = next_next
                    if pos + 1 >= data.len() {
                        return Err(
                            "RLE 数据不完整：非透明色长游程缺少长度低字节和颜色字节".to_string()
                        );
                    }
                    let lo = data[pos] as usize;
                    let color = data[pos + 1];
                    pos += 2;
                    (((n & 0x3F) as usize) << 8 | lo, color)
                };

                for _ in 0..run {
                    if x >= width {
                        return Err(format!("RLE 行过长：行 {} 列 {}", y, x));
                    }
                    output[row_start + x] = color;
                    x += 1;
                }
            } else {
                // 单像素：颜色 b（任何非零字节）
                output[row_start + x] = b;
                x += 1;
            }
        }

        // 若行像素填满后未消费 EOL，需跳过 0x00 0x00
        if !broke_on_eol && pos + 1 < data.len() && data[pos] == 0x00 && data[pos + 1] == 0x00 {
            pos += 2;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encode_decode_roundtrip() {
        // 4x4 位图，含多种游程
        let bitmap: Vec<u8> = vec![
            5, 5, 5, 5, // 行 0：游程 4，color=5
            0, 1, 2, 3, // 行 1：4 个单像素
            200, 200, 200, 200, // 行 2：颜色 > 127 的游程
            0, 0, 0, 0, // 行 3：颜色 0 的游程
        ];
        let encoded = encode_rle(&bitmap, 4, 4);
        let decoded = decode_rle(&encoded, 4, 4).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_long_run_split() {
        // 宽度 300 的行，颜色 5 重复 300 次
        let width = 300;
        let bitmap = vec![5u8; width];
        let encoded = encode_rle(&bitmap, width, 1);
        let decoded = decode_rle(&encoded, width, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_color_zero_run() {
        // 颜色 0 的游程不能用单字节形式（0x00 是转义码）
        let bitmap: Vec<u8> = vec![0, 0, 0, 7];
        let encoded = encode_rle(&bitmap, 4, 1);
        let decoded = decode_rle(&encoded, 4, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_large_run_color_zero() {
        // 透明色长游程（run > 63）：应使用 3 字节形式
        let width = 500;
        let bitmap = vec![0u8; width];
        let encoded = encode_rle(&bitmap, width, 1);
        let decoded = decode_rle(&encoded, width, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_large_run_nonzero() {
        // 非透明色长游程（run > 63）：应使用 4 字节形式
        let width = 500;
        let bitmap = vec![5u8; width];
        let encoded = encode_rle(&bitmap, width, 1);
        let decoded = decode_rle(&encoded, width, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_color_above_127() {
        // 颜色 > 127 且 != 0xFF 的单像素和游程
        let bitmap: Vec<u8> = vec![200, 200, 200, 201];
        let encoded = encode_rle(&bitmap, 4, 1);
        let decoded = decode_rle(&encoded, 4, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_transparent_0xff_encodes_as_nonzero_run() {
        // 0xFF 不再被当作透明色，而是普通非透明色
        // 0xFF 使用扩展形式编码（run=3 > 2），解码后保持 0xFF
        let bitmap: Vec<u8> = vec![0xFF, 0xFF, 0xFF, 5];
        let encoded = encode_rle(&bitmap, 4, 1);
        let decoded = decode_rle(&encoded, 4, 1).unwrap();
        // 0xFF 解码后保持 0xFF（非透明色扩展形式）
        assert_eq!(decoded, vec![0xFF, 0xFF, 0xFF, 5]);
        // 编码：0x00 + 0x83 + 0xFF（非透明色游程3）+ 0x05（单像素）+ 0x00 0x00（EOL）
        assert_eq!(encoded, vec![0x00, 0x83, 0xFF, 0x05, 0x00, 0x00]);
    }

    #[test]
    fn test_mixed_runs() {
        // 混合游程：透明 → 非透明 → 透明
        let width = 100;
        let mut bitmap = vec![0u8; width];
        for i in 30..70 {
            bitmap[i] = 5;
        }
        let encoded = encode_rle(&bitmap, width, 1);
        let decoded = decode_rle(&encoded, width, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_run_exactly_63() {
        // run = 63（短游程上限）
        let width = 63;
        let bitmap = vec![5u8; width];
        let encoded = encode_rle(&bitmap, width, 1);
        let decoded = decode_rle(&encoded, width, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_run_exactly_64() {
        // run = 64（长游程下限）
        let width = 64;
        let bitmap = vec![5u8; width];
        let encoded = encode_rle(&bitmap, width, 1);
        let decoded = decode_rle(&encoded, width, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_run_16383_max() {
        // run = 16383（最大游程）
        let width = 16383;
        let bitmap = vec![5u8; width];
        let encoded = encode_rle(&bitmap, width, 1);
        let decoded = decode_rle(&encoded, width, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_run_over_16383_split() {
        // run > 16383：应拆分为多段
        let width = 20000;
        let bitmap = vec![5u8; width];
        let encoded = encode_rle(&bitmap, width, 1);
        let decoded = decode_rle(&encoded, width, 1).unwrap();
        assert_eq!(decoded, bitmap);
    }

    #[test]
    fn test_realistic_subtitle_line() {
        // 模拟真实字幕行：大量透明 + 少量文字
        let width = 1920;
        let mut bitmap = vec![0u8; width];
        // 中间 200 像素是文字（color=3）
        for i in 860..1060 {
            bitmap[i] = 3;
        }
        let encoded = encode_rle(&bitmap, width, 1);
        let decoded = decode_rle(&encoded, width, 1).unwrap();
        assert_eq!(decoded, bitmap);
        // 透明区域应使用透明色长游程（高效）
        assert!(encoded.len() < width);
    }

    #[test]
    fn test_full_frame_transparent() {
        // 全透明帧（常见于字幕间隙）
        let width = 1920;
        let height = 1080;
        let bitmap = vec![0u8; width * height];
        let encoded = encode_rle(&bitmap, width, height);
        let decoded = decode_rle(&encoded, width, height).unwrap();
        assert_eq!(decoded, bitmap);
    }
}
