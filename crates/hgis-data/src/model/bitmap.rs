//! 位图：选择/过滤位图与空值有效性位图（LSB-first，按 u64 打包）。
//!
//! - [`Bitmap`] 是不可变位图，内部 `Arc<[u64]>` + `bit_offset` + `len`，切片为 O(1) 零拷贝；
//! - [`BitmapBuilder`] 用于逐位构造；
//! - 支持 `and` / `or` / `not` / `count_ones` / `indices` 与 serde 往返（保留原始位偏移）。

use std::fmt;
use std::sync::Arc;

use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{DataError, Result};

/// 不可变位图。
#[derive(Debug, Clone)]
pub struct Bitmap {
    data: Arc<[u64]>,
    bit_offset: usize,
    len: usize,
}

impl Bitmap {
    /// 长度为 `len` 的位图，全部置为 `value`。
    pub fn new(len: usize, value: bool) -> Self {
        let words = len.div_ceil(64);
        let fill = if value { u64::MAX } else { 0 };
        let mut data = vec![fill; words];
        if value && len % 64 != 0 {
            // 末尾多余位清零，便于调试与序列化比较
            if let Some(last) = data.last_mut() {
                *last = (1u64 << (len % 64)) - 1;
            }
        }
        Self {
            data: Arc::from(data),
            bit_offset: 0,
            len,
        }
    }

    /// 空位图（长度 0）。
    pub fn empty() -> Self {
        Self::new(0, false)
    }

    /// 由布尔序列构造。
    pub fn from_bools(values: &[bool]) -> Self {
        let mut builder = BitmapBuilder::with_capacity(values.len());
        for &value in values {
            builder.push(value);
        }
        builder.finish()
    }

    /// 由置位下标集合构造（长度 `len`，其余位为 0）。
    pub fn from_indices(len: usize, indices: impl IntoIterator<Item = usize>) -> Result<Self> {
        let mut builder = BitmapBuilder::with_capacity(len);
        builder.resize(len, false);
        for index in indices {
            if index >= len {
                return Err(DataError::InvalidSelection(format!(
                    "位图下标越界: {index} >= {len}"
                )));
            }
            builder.set(index, true);
        }
        Ok(builder.finish())
    }

    /// 长度（位数）。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 读取第 `index` 位；越界 panic。
    pub fn get(&self, index: usize) -> bool {
        assert!(index < self.len, "位图下标越界: {index} >= {}", self.len);
        let bit = self.bit_offset + index;
        (self.data[bit / 64] >> (bit % 64)) & 1 != 0
    }

    /// 读取第 `index` 位；越界返回 `None`。
    pub fn try_get(&self, index: usize) -> Option<bool> {
        if index < self.len {
            Some(self.get(index))
        } else {
            None
        }
    }

    /// 置 1 的位数。
    pub fn count_ones(&self) -> usize {
        let mut count = 0usize;
        for index in 0..self.len {
            if self.get(index) {
                count += 1;
            }
        }
        count
    }

    /// 置 0 的位数。
    pub fn count_zeros(&self) -> usize {
        self.len - self.count_ones()
    }

    /// 是否全部为 1（空位图返回 `true`）。
    pub fn is_all_set(&self) -> bool {
        (0..self.len).all(|index| self.get(index))
    }

    /// 是否全部为 0（空位图返回 `true`）。
    pub fn is_all_unset(&self) -> bool {
        (0..self.len).all(|index| !self.get(index))
    }

    /// 逐位迭代。
    pub fn iter(&self) -> impl Iterator<Item = bool> + '_ {
        (0..self.len).map(|index| self.get(index))
    }

    /// 置 1 的下标迭代。
    pub fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.len).filter(|&index| self.get(index))
    }

    /// 零拷贝切片（`offset + len <= self.len`）；共享底层缓冲，仅调整位偏移。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len,
            "位图切片越界: offset={offset}, len={len}, 位图长度={}",
            self.len
        );
        Self {
            data: Arc::clone(&self.data),
            bit_offset: self.bit_offset + offset,
            len,
        }
    }

    /// 与运算（长度须一致）。
    pub fn and(&self, other: &Self) -> Result<Self> {
        self.zip_with(other, |a, b| a && b)
    }

    /// 或运算（长度须一致）。
    pub fn or(&self, other: &Self) -> Result<Self> {
        self.zip_with(other, |a, b| a || b)
    }

    /// 与非运算 `self && !other`（长度须一致）。
    pub fn and_not(&self, other: &Self) -> Result<Self> {
        self.zip_with(other, |a, b| a && !b)
    }

    /// 取反（保留长度）。
    pub fn not(&self) -> Self {
        let mut builder = BitmapBuilder::with_capacity(self.len);
        for index in 0..self.len {
            builder.push(!self.get(index));
        }
        builder.finish()
    }

    fn zip_with(&self, other: &Self, op: impl Fn(bool, bool) -> bool) -> Result<Self> {
        if self.len != other.len {
            return Err(DataError::InvalidSelection(format!(
                "位图长度不一致: {} vs {}",
                self.len, other.len
            )));
        }
        let mut builder = BitmapBuilder::with_capacity(self.len);
        for index in 0..self.len {
            builder.push(op(self.get(index), other.get(index)));
        }
        Ok(builder.finish())
    }

    /// 底层缓冲字节数（共享缓冲按完整大小计）。
    pub fn memory_size(&self) -> usize {
        self.data.len() * std::mem::size_of::<u64>()
    }

    /// 是否与另一位图共享底层缓冲（零拷贝切片后为 `true`）。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.data, &other.data)
    }

    /// 由原始字与位偏移重建（校验边界）。
    pub fn from_raw(words: Vec<u64>, bit_offset: usize, len: usize) -> Result<Self> {
        let needed = bit_offset
            .checked_add(len)
            .ok_or_else(|| DataError::InvalidSelection("位图范围溢出".to_string()))?;
        if len == 0 {
            return Ok(Self {
                data: Arc::from(Vec::<u64>::new()),
                bit_offset: 0,
                len: 0,
            });
        }
        if needed > words.len() * 64 {
            return Err(DataError::InvalidSelection(format!(
                "位图字数量不足: 需要 {} 位，仅有 {} 位",
                needed,
                words.len() * 64
            )));
        }
        Ok(Self {
            data: Arc::from(words),
            bit_offset,
            len,
        })
    }

    /// 原始字（只读）。
    pub fn words(&self) -> &[u64] {
        &self.data
    }

    /// 位偏移（切片后非 0）。
    pub fn bit_offset(&self) -> usize {
        self.bit_offset
    }
}

impl Default for Bitmap {
    fn default() -> Self {
        Self::empty()
    }
}

impl PartialEq for Bitmap {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}

impl Eq for Bitmap {}

impl fmt::Display for Bitmap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bitmap(len={}, ones={})", self.len, self.count_ones())
    }
}

/// 位图构造器。
#[derive(Debug, Clone, Default)]
pub struct BitmapBuilder {
    words: Vec<u64>,
    len: usize,
}

impl BitmapBuilder {
    /// 空构造器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 预留 `capacity_bits` 位的容量。
    pub fn with_capacity(capacity_bits: usize) -> Self {
        Self {
            words: Vec::with_capacity(capacity_bits.div_ceil(64)),
            len: 0,
        }
    }

    /// 当前位数。
    pub fn len(&self) -> usize {
        self.len
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 追加一位。
    pub fn push(&mut self, value: bool) {
        let word_index = self.len / 64;
        let bit_index = self.len % 64;
        if bit_index == 0 {
            self.words.push(0);
        }
        if value {
            self.words[word_index] |= 1u64 << bit_index;
        }
        self.len += 1;
    }

    /// 追加另一位图（保持顺序）。
    pub fn extend(&mut self, other: &Bitmap) {
        for index in 0..other.len() {
            self.push(other.get(index));
        }
    }

    /// 追加布尔序列。
    pub fn extend_bools(&mut self, values: impl IntoIterator<Item = bool>) {
        for value in values {
            self.push(value);
        }
    }

    /// 将长度扩展到 `len`，新增位填 `value`（仅支持扩展，不支持截断）。
    pub fn resize(&mut self, len: usize, value: bool) {
        assert!(len >= self.len, "BitmapBuilder::resize 不支持截断");
        while self.len < len {
            self.push(value);
        }
    }

    /// 设置第 `index` 位（`index < len`）。
    pub fn set(&mut self, index: usize, value: bool) {
        assert!(
            index < self.len,
            "BitmapBuilder::set 下标越界: {index} >= {}",
            self.len
        );
        let word_index = index / 64;
        let bit_index = index % 64;
        if value {
            self.words[word_index] |= 1u64 << bit_index;
        } else {
            self.words[word_index] &= !(1u64 << bit_index);
        }
    }

    /// 完成构造。
    pub fn finish(self) -> Bitmap {
        Bitmap {
            data: Arc::from(self.words),
            bit_offset: 0,
            len: self.len,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct BitmapRepr {
    len: usize,
    bit_offset: usize,
    words: Vec<u64>,
}

impl Serialize for Bitmap {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        BitmapRepr {
            len: self.len,
            bit_offset: self.bit_offset,
            words: self.data.to_vec(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Bitmap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let repr = BitmapRepr::deserialize(deserializer)?;
        Bitmap::from_raw(repr.words, repr.bit_offset, repr.len).map_err(D::Error::custom)
    }
}
