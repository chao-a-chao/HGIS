//! 属性列（Arrow 风格列式数组 + 空值有效性位图 + 标量/构建器）。
//!
//! 支持类型：[`FieldType`] 对应的 `Bool` / `Int32` / `Int64` / `Float32` / `Float64` /
//! `Utf8` / `Binary`；所有数组的 `slice` 为零拷贝（共享 `Arc` 缓冲，仅调整元素偏移）。

use std::sync::Arc;

use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{DataError, Result};
use crate::model::bitmap::{Bitmap, BitmapBuilder};
use crate::model::schema::FieldType;

/// 单个属性值（行视图取值结果）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Scalar {
    /// 空值。
    Null,
    /// 布尔。
    Bool(bool),
    /// 32 位整数。
    Int32(i32),
    /// 64 位整数。
    Int64(i64),
    /// 32 位浮点。
    Float32(f32),
    /// 64 位浮点。
    Float64(f64),
    /// UTF-8 字符串。
    Utf8(String),
    /// 二进制字节串。
    Binary(Vec<u8>),
}

impl Scalar {
    /// 对应字段类型（`Null` 返回 `None`）。
    pub fn data_type(&self) -> Option<FieldType> {
        match self {
            Self::Null => None,
            Self::Bool(_) => Some(FieldType::Bool),
            Self::Int32(_) => Some(FieldType::Int32),
            Self::Int64(_) => Some(FieldType::Int64),
            Self::Float32(_) => Some(FieldType::Float32),
            Self::Float64(_) => Some(FieldType::Float64),
            Self::Utf8(_) => Some(FieldType::Utf8),
            Self::Binary(_) => Some(FieldType::Binary),
        }
    }

    /// 是否为空值。
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// 取布尔值。
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// 取整数（Int32 自动提升为 i64）。
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int32(value) => Some(i64::from(*value)),
            Self::Int64(value) => Some(*value),
            _ => None,
        }
    }

    /// 取浮点（仅 Float32 / Float64）。
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float32(value) => Some(f64::from(*value)),
            Self::Float64(value) => Some(*value),
            _ => None,
        }
    }

    /// 取字符串。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Utf8(value) => Some(value.as_str()),
            _ => None,
        }
    }

    /// 取字节串。
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Binary(value) => Some(value.as_slice()),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// BooleanArray
// ---------------------------------------------------------------------------

/// 布尔数组。
#[derive(Debug, Clone)]
pub struct BooleanArray {
    values: Bitmap,
    validity: Bitmap,
}

impl BooleanArray {
    /// 构造并校验（值位图与有效性位图长度一致）。
    pub fn new(values: Bitmap, validity: Bitmap) -> Result<Self> {
        if values.len() != validity.len() {
            return Err(DataError::InvalidColumn(format!(
                "布尔数组值长度 {} 与有效性长度 {} 不一致",
                values.len(),
                validity.len()
            )));
        }
        Ok(Self { values, validity })
    }

    /// 由布尔值序列构造（全部有效）。
    pub fn from_values(values: impl IntoIterator<Item = bool>) -> Self {
        let values: Vec<bool> = values.into_iter().collect();
        let validity = Bitmap::new(values.len(), true);
        Self {
            values: Bitmap::from_bools(&values),
            validity,
        }
    }

    /// 长度。
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 是否空值。
    pub fn is_null(&self, index: usize) -> bool {
        assert!(
            index < self.len(),
            "布尔数组下标越界: {index} >= {}",
            self.len()
        );
        !self.validity.get(index)
    }

    /// 是否有效。
    pub fn is_valid(&self, index: usize) -> bool {
        !self.is_null(index)
    }

    /// 值位图。
    pub fn values(&self) -> &Bitmap {
        &self.values
    }

    /// 有效性位图。
    pub fn validity(&self) -> &Bitmap {
        &self.validity
    }

    /// 取第 `index` 个值（空值返回 `None`）。
    pub fn get(&self, index: usize) -> Option<bool> {
        assert!(
            index < self.len(),
            "布尔数组下标越界: {index} >= {}",
            self.len()
        );
        if self.validity.get(index) {
            Some(self.values.get(index))
        } else {
            None
        }
    }

    /// 取第 `index` 个标量。
    pub fn scalar(&self, index: usize) -> Scalar {
        match self.get(index) {
            Some(value) => Scalar::Bool(value),
            None => Scalar::Null,
        }
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len(),
            "布尔数组切片越界: offset={offset}, len={len}, 长度={}",
            self.len()
        );
        Self {
            values: self.values.slice(offset, len),
            validity: self.validity.slice(offset, len),
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        if self.values.len() != self.validity.len() {
            return Err(DataError::InvalidColumn(format!(
                "布尔数组值长度 {} 与有效性长度 {} 不一致",
                self.values.len(),
                self.validity.len()
            )));
        }
        Ok(())
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.values.memory_size() + self.validity.memory_size()
    }

    /// 是否共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.values.shares_buffers_with(&other.values)
            && self.validity.shares_buffers_with(&other.validity)
    }
}

// ---------------------------------------------------------------------------
// 数值数组（Int32 / Int64 / Float32 / Float64）
// ---------------------------------------------------------------------------

macro_rules! numeric_array {
    ($name:ident, $repr:ident, $ty:ty, $scalar:ident) => {
        /// 数值数组（连续缓冲 + 有效性位图）。
        #[derive(Debug, Clone)]
        pub struct $name {
            values: Arc<[$ty]>,
            validity: Bitmap,
            offset: usize,
            len: usize,
        }

        impl $name {
            /// 由值缓冲与有效性位图构造（全数组）。
            pub fn new(values: Vec<$ty>, validity: Bitmap) -> Result<Self> {
                if validity.len() != values.len() {
                    return Err(DataError::InvalidColumn(format!(
                        "{} 长度 {} 与有效性长度 {} 不一致",
                        stringify!($name),
                        values.len(),
                        validity.len()
                    )));
                }
                let len = values.len();
                Ok(Self {
                    values: Arc::from(values),
                    validity,
                    offset: 0,
                    len,
                })
            }

            /// 由值缓冲构造（全部有效）。
            pub fn from_values(values: Vec<$ty>) -> Self {
                let len = values.len();
                Self {
                    values: Arc::from(values),
                    validity: Bitmap::new(len, true),
                    offset: 0,
                    len,
                }
            }

            /// 长度。
            pub fn len(&self) -> usize {
                self.len
            }

            /// 是否为空。
            pub fn is_empty(&self) -> bool {
                self.len == 0
            }

            /// 是否空值。
            pub fn is_null(&self, index: usize) -> bool {
                assert!(
                    index < self.len,
                    "{} 下标越界: {index} >= {}",
                    stringify!($name),
                    self.len
                );
                !self.validity.get(index)
            }

            /// 是否有效。
            pub fn is_valid(&self, index: usize) -> bool {
                !self.is_null(index)
            }

            /// 完整值缓冲（切片共享）。
            pub fn values_raw(&self) -> &[$ty] {
                &self.values
            }

            /// 元素偏移（切片后非 0）。
            pub fn offset(&self) -> usize {
                self.offset
            }

            /// 当前切片对应的有效性位图。
            pub fn validity(&self) -> &Bitmap {
                &self.validity
            }

            /// 取第 `index` 个值（空值返回 `None`）。
            pub fn get(&self, index: usize) -> Option<$ty> {
                assert!(
                    index < self.len,
                    "{} 下标越界: {index} >= {}",
                    stringify!($name),
                    self.len
                );
                if self.validity.get(index) {
                    Some(self.values[self.offset + index])
                } else {
                    None
                }
            }

            /// 取第 `index` 个标量。
            pub fn scalar(&self, index: usize) -> Scalar {
                match self.get(index) {
                    Some(value) => Scalar::$scalar(value),
                    None => Scalar::Null,
                }
            }

            /// 零拷贝切片。
            pub fn slice(&self, offset: usize, len: usize) -> Self {
                assert!(
                    offset.saturating_add(len) <= self.len,
                    "{} 切片越界: offset={offset}, len={len}, 长度={}",
                    stringify!($name),
                    self.len
                );
                Self {
                    values: Arc::clone(&self.values),
                    validity: self.validity.slice(offset, len),
                    offset: self.offset + offset,
                    len,
                }
            }

            /// 校验不变量。
            pub fn validate(&self) -> Result<()> {
                if self.validity.len() != self.len {
                    return Err(DataError::InvalidColumn(format!(
                        "{} 有效性长度 {} 与数组长度 {} 不一致",
                        stringify!($name),
                        self.validity.len(),
                        self.len
                    )));
                }
                if self.offset + self.len > self.values.len() {
                    return Err(DataError::InvalidColumn(format!(
                        "{} 范围越界: offset={}, len={}, 值数量={}",
                        stringify!($name),
                        self.offset,
                        self.len,
                        self.values.len()
                    )));
                }
                Ok(())
            }

            /// 底层缓冲字节数。
            pub fn memory_size(&self) -> usize {
                self.values.len() * std::mem::size_of::<$ty>() + self.validity.memory_size()
            }

            /// 是否共享底层缓冲。
            pub fn shares_buffers_with(&self, other: &Self) -> bool {
                Arc::ptr_eq(&self.values, &other.values)
                    && self.validity.shares_buffers_with(&other.validity)
            }
        }

        #[derive(Serialize, Deserialize)]
        struct $repr {
            values: Vec<$ty>,
            validity: Bitmap,
            offset: usize,
            len: usize,
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                $repr {
                    values: self.values.to_vec(),
                    validity: self.validity.clone(),
                    offset: self.offset,
                    len: self.len,
                }
                .serialize(serializer)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(
                deserializer: D,
            ) -> std::result::Result<Self, D::Error> {
                let repr = $repr::deserialize(deserializer)?;
                let array = Self {
                    values: Arc::from(repr.values),
                    validity: repr.validity,
                    offset: repr.offset,
                    len: repr.len,
                };
                array.validate().map_err(D::Error::custom)?;
                Ok(array)
            }
        }
    };
}

numeric_array!(Int32Array, Int32ArrayRepr, i32, Int32);
numeric_array!(Int64Array, Int64ArrayRepr, i64, Int64);
numeric_array!(Float32Array, Float32ArrayRepr, f32, Float32);
numeric_array!(Float64Array, Float64ArrayRepr, f64, Float64);

// ---------------------------------------------------------------------------
// 字节/字符串数组
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct BytesArray {
    data: Arc<[u8]>,
    offsets: Arc<[i32]>,
    validity: Bitmap,
    offset: usize,
    len: usize,
}

impl BytesArray {
    fn new(data: Vec<u8>, offsets: Vec<i32>, validity: Bitmap) -> Result<Self> {
        if offsets.is_empty() {
            return Err(DataError::InvalidColumn("字节数组偏移为空".to_string()));
        }
        if offsets[0] != 0 {
            return Err(DataError::InvalidColumn(format!(
                "字节数组偏移首项应为 0，实际 {}",
                offsets[0]
            )));
        }
        let mut previous = 0i32;
        for &value in &offsets {
            if value < previous {
                return Err(DataError::InvalidColumn(format!(
                    "字节数组偏移非单调递增: {previous} -> {value}"
                )));
            }
            if value as usize > data.len() {
                return Err(DataError::InvalidColumn(format!(
                    "字节数组偏移 {value} 超出数据长度 {}",
                    data.len()
                )));
            }
            previous = value;
        }
        let len = offsets.len() - 1;
        if validity.len() != len {
            return Err(DataError::InvalidColumn(format!(
                "字节数组有效性长度 {} 与数组长度 {len} 不一致",
                validity.len()
            )));
        }
        Ok(Self {
            data: Arc::from(data),
            offsets: Arc::from(offsets),
            validity,
            offset: 0,
            len,
        })
    }

    fn from_iter<I, B>(values: I) -> Self
    where
        I: IntoIterator<Item = Option<B>>,
        B: AsRef<[u8]>,
    {
        let mut data = Vec::new();
        let mut offsets = vec![0i32];
        let mut validity = BitmapBuilder::new();
        let mut len = 0usize;
        for value in values {
            match value {
                Some(bytes) => {
                    data.extend_from_slice(bytes.as_ref());
                    validity.push(true);
                }
                None => validity.push(false),
            }
            // 迭代构造假定单列不超过 i32 上限；超限时截断偏移并保持长度一致
            let end = data.len().min(i32::MAX as usize);
            offsets.push(end as i32);
            len += 1;
        }
        Self {
            data: Arc::from(data),
            offsets: Arc::from(offsets),
            validity: validity.finish(),
            offset: 0,
            len,
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn is_null(&self, index: usize) -> bool {
        assert!(
            index < self.len,
            "字节数组下标越界: {index} >= {}",
            self.len
        );
        !self.validity.get(index)
    }

    fn bytes(&self, index: usize) -> Option<&[u8]> {
        assert!(
            index < self.len,
            "字节数组下标越界: {index} >= {}",
            self.len
        );
        if !self.validity.get(index) {
            return None;
        }
        let element = self.offset + index;
        let start = self.offsets[element] as usize;
        let end = self.offsets[element + 1] as usize;
        Some(&self.data[start..end])
    }

    fn slice(&self, offset: usize, len: usize) -> Self {
        assert!(
            offset.saturating_add(len) <= self.len,
            "字节数组切片越界: offset={offset}, len={len}, 长度={}",
            self.len
        );
        Self {
            data: Arc::clone(&self.data),
            offsets: Arc::clone(&self.offsets),
            validity: self.validity.slice(offset, len),
            offset: self.offset + offset,
            len,
        }
    }

    fn validate(&self) -> Result<()> {
        if self.offsets.is_empty() {
            return Err(DataError::InvalidColumn("字节数组偏移为空".to_string()));
        }
        if self.offsets[0] != 0 {
            return Err(DataError::InvalidColumn(format!(
                "字节数组偏移首项应为 0，实际 {}",
                self.offsets[0]
            )));
        }
        let mut previous = 0i32;
        for &value in self.offsets.iter() {
            if value < previous {
                return Err(DataError::InvalidColumn(format!(
                    "字节数组偏移非单调递增: {previous} -> {value}"
                )));
            }
            if value as usize > self.data.len() {
                return Err(DataError::InvalidColumn(format!(
                    "字节数组偏移 {value} 超出数据长度 {}",
                    self.data.len()
                )));
            }
            previous = value;
        }
        if self.validity.len() != self.len {
            return Err(DataError::InvalidColumn(format!(
                "字节数组有效性长度 {} 与数组长度 {} 不一致",
                self.validity.len(),
                self.len
            )));
        }
        if self.offset + self.len + 1 > self.offsets.len() {
            return Err(DataError::InvalidColumn(format!(
                "字节数组范围越界: offset={}, len={}, 偏移数={}",
                self.offset,
                self.len,
                self.offsets.len()
            )));
        }
        Ok(())
    }

    fn memory_size(&self) -> usize {
        self.data.len()
            + self.offsets.len() * std::mem::size_of::<i32>()
            + self.validity.memory_size()
    }

    fn shares_buffers_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.data, &other.data)
            && Arc::ptr_eq(&self.offsets, &other.offsets)
            && self.validity.shares_buffers_with(&other.validity)
    }
}

/// UTF-8 字符串数组。
#[derive(Debug, Clone)]
pub struct StringArray {
    inner: BytesArray,
}

impl StringArray {
    /// 构造并校验（UTF-8 合法性）。
    pub fn new(data: Vec<u8>, offsets: Vec<i32>, validity: Bitmap) -> Result<Self> {
        if let Err(err) = std::str::from_utf8(&data) {
            return Err(DataError::InvalidColumn(format!(
                "字符串数组数据不是合法 UTF-8: {err}"
            )));
        }
        Ok(Self {
            inner: BytesArray::new(data, offsets, validity)?,
        })
    }

    /// 由字符串序列构造（`None` 为空值）。
    pub fn from_strings<I, S>(values: I) -> Self
    where
        I: IntoIterator<Item = Option<S>>,
        S: AsRef<str>,
    {
        let mut data = Vec::new();
        let mut offsets = vec![0i32];
        let mut validity = BitmapBuilder::new();
        let mut len = 0usize;
        for value in values {
            match value {
                Some(text) => {
                    data.extend_from_slice(text.as_ref().as_bytes());
                    validity.push(true);
                }
                None => validity.push(false),
            }
            offsets.push(data.len().min(i32::MAX as usize) as i32);
            len += 1;
        }
        Self {
            inner: BytesArray {
                data: Arc::from(data),
                offsets: Arc::from(offsets),
                validity: validity.finish(),
                offset: 0,
                len,
            },
        }
    }

    /// 长度。
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.inner.len() == 0
    }

    /// 是否空值。
    pub fn is_null(&self, index: usize) -> bool {
        self.inner.is_null(index)
    }

    /// 是否有效。
    pub fn is_valid(&self, index: usize) -> bool {
        !self.inner.is_null(index)
    }

    /// 取第 `index` 个字符串（空值返回 `None`）。
    pub fn get(&self, index: usize) -> Option<&str> {
        self.inner.bytes(index).map(|bytes| {
            std::str::from_utf8(bytes).expect("StringArray 数据在构造时已校验为 UTF-8")
        })
    }

    /// 取第 `index` 个标量。
    pub fn scalar(&self, index: usize) -> Scalar {
        match self.get(index) {
            Some(value) => Scalar::Utf8(value.to_string()),
            None => Scalar::Null,
        }
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        Self {
            inner: self.inner.slice(offset, len),
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        self.inner.validate()?;
        if let Err(err) = std::str::from_utf8(&self.inner.data) {
            return Err(DataError::InvalidColumn(format!(
                "字符串数组数据不是合法 UTF-8: {err}"
            )));
        }
        Ok(())
    }

    /// 有效性位图。
    pub fn validity(&self) -> &Bitmap {
        &self.inner.validity
    }

    /// 元素偏移（切片后非 0）。
    pub fn offset(&self) -> usize {
        self.inner.offset
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.inner.memory_size()
    }

    /// 是否共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.inner.shares_buffers_with(&other.inner)
    }

    /// 原始字节数据。
    pub fn data_raw(&self) -> &[u8] {
        &self.inner.data
    }

    /// 原始偏移。
    pub fn offsets(&self) -> &[i32] {
        &self.inner.offsets
    }
}

/// 二进制字节串数组。
#[derive(Debug, Clone)]
pub struct BinaryArray {
    inner: BytesArray,
}

impl BinaryArray {
    /// 构造并校验。
    pub fn new(data: Vec<u8>, offsets: Vec<i32>, validity: Bitmap) -> Result<Self> {
        Ok(Self {
            inner: BytesArray::new(data, offsets, validity)?,
        })
    }

    /// 由字节串序列构造（`None` 为空值）。
    pub fn from_bytes<I, B>(values: I) -> Self
    where
        I: IntoIterator<Item = Option<B>>,
        B: AsRef<[u8]>,
    {
        Self {
            inner: BytesArray::from_iter(values),
        }
    }

    /// 长度。
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.inner.len() == 0
    }

    /// 是否空值。
    pub fn is_null(&self, index: usize) -> bool {
        self.inner.is_null(index)
    }

    /// 是否有效。
    pub fn is_valid(&self, index: usize) -> bool {
        !self.inner.is_null(index)
    }

    /// 取第 `index` 个字节串（空值返回 `None`）。
    pub fn get(&self, index: usize) -> Option<&[u8]> {
        self.inner.bytes(index)
    }

    /// 取第 `index` 个标量。
    pub fn scalar(&self, index: usize) -> Scalar {
        match self.get(index) {
            Some(value) => Scalar::Binary(value.to_vec()),
            None => Scalar::Null,
        }
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        Self {
            inner: self.inner.slice(offset, len),
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        self.inner.validate()
    }

    /// 有效性位图。
    pub fn validity(&self) -> &Bitmap {
        &self.inner.validity
    }

    /// 元素偏移（切片后非 0）。
    pub fn offset(&self) -> usize {
        self.inner.offset
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        self.inner.memory_size()
    }

    /// 是否共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        self.inner.shares_buffers_with(&other.inner)
    }

    /// 原始字节数据。
    pub fn data_raw(&self) -> &[u8] {
        &self.inner.data
    }

    /// 原始偏移。
    pub fn offsets(&self) -> &[i32] {
        &self.inner.offsets
    }
}

// ---------------------------------------------------------------------------
// Column
// ---------------------------------------------------------------------------

/// 属性列（类型化数组的统一枚举）。
#[derive(Debug, Clone)]
pub enum Column {
    /// 布尔列。
    Bool(BooleanArray),
    /// 32 位整数列。
    Int32(Int32Array),
    /// 64 位整数列。
    Int64(Int64Array),
    /// 32 位浮点列。
    Float32(Float32Array),
    /// 64 位浮点列。
    Float64(Float64Array),
    /// UTF-8 字符串列。
    Utf8(StringArray),
    /// 二进制列。
    Binary(BinaryArray),
}

impl From<BooleanArray> for Column {
    fn from(array: BooleanArray) -> Self {
        Self::Bool(array)
    }
}
impl From<Int32Array> for Column {
    fn from(array: Int32Array) -> Self {
        Self::Int32(array)
    }
}
impl From<Int64Array> for Column {
    fn from(array: Int64Array) -> Self {
        Self::Int64(array)
    }
}
impl From<Float32Array> for Column {
    fn from(array: Float32Array) -> Self {
        Self::Float32(array)
    }
}
impl From<Float64Array> for Column {
    fn from(array: Float64Array) -> Self {
        Self::Float64(array)
    }
}
impl From<StringArray> for Column {
    fn from(array: StringArray) -> Self {
        Self::Utf8(array)
    }
}
impl From<BinaryArray> for Column {
    fn from(array: BinaryArray) -> Self {
        Self::Binary(array)
    }
}

impl Column {
    /// 全空值列。
    pub fn nulls(data_type: FieldType, len: usize) -> Self {
        match data_type {
            FieldType::Bool => Column::Bool(BooleanArray {
                values: Bitmap::new(len, false),
                validity: Bitmap::new(len, false),
            }),
            FieldType::Int32 => Column::Int32(Int32Array {
                values: Arc::from(vec![0i32; len]),
                validity: Bitmap::new(len, false),
                offset: 0,
                len,
            }),
            FieldType::Int64 => Column::Int64(Int64Array {
                values: Arc::from(vec![0i64; len]),
                validity: Bitmap::new(len, false),
                offset: 0,
                len,
            }),
            FieldType::Float32 => Column::Float32(Float32Array {
                values: Arc::from(vec![0f32; len]),
                validity: Bitmap::new(len, false),
                offset: 0,
                len,
            }),
            FieldType::Float64 => Column::Float64(Float64Array {
                values: Arc::from(vec![0f64; len]),
                validity: Bitmap::new(len, false),
                offset: 0,
                len,
            }),
            FieldType::Utf8 => Column::Utf8(StringArray::from_strings(std::iter::repeat_n(
                None::<&str>,
                len,
            ))),
            FieldType::Binary => Column::Binary(BinaryArray::from_bytes(std::iter::repeat_n(
                None::<&[u8]>,
                len,
            ))),
        }
    }

    /// 列类型。
    pub fn data_type(&self) -> FieldType {
        match self {
            Self::Bool(_) => FieldType::Bool,
            Self::Int32(_) => FieldType::Int32,
            Self::Int64(_) => FieldType::Int64,
            Self::Float32(_) => FieldType::Float32,
            Self::Float64(_) => FieldType::Float64,
            Self::Utf8(_) => FieldType::Utf8,
            Self::Binary(_) => FieldType::Binary,
        }
    }

    /// 行数。
    pub fn len(&self) -> usize {
        match self {
            Self::Bool(array) => array.len(),
            Self::Int32(array) => array.len(),
            Self::Int64(array) => array.len(),
            Self::Float32(array) => array.len(),
            Self::Float64(array) => array.len(),
            Self::Utf8(array) => array.len(),
            Self::Binary(array) => array.len(),
        }
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 第 `index` 行是否为空值。
    pub fn is_null(&self, index: usize) -> bool {
        match self {
            Self::Bool(array) => array.is_null(index),
            Self::Int32(array) => array.is_null(index),
            Self::Int64(array) => array.is_null(index),
            Self::Float32(array) => array.is_null(index),
            Self::Float64(array) => array.is_null(index),
            Self::Utf8(array) => array.is_null(index),
            Self::Binary(array) => array.is_null(index),
        }
    }

    /// 第 `index` 行是否有效。
    pub fn is_valid(&self, index: usize) -> bool {
        !self.is_null(index)
    }

    /// 取第 `index` 行标量（空值返回 [`Scalar::Null`]）。
    pub fn scalar(&self, index: usize) -> Scalar {
        match self {
            Self::Bool(array) => array.scalar(index),
            Self::Int32(array) => array.scalar(index),
            Self::Int64(array) => array.scalar(index),
            Self::Float32(array) => array.scalar(index),
            Self::Float64(array) => array.scalar(index),
            Self::Utf8(array) => array.scalar(index),
            Self::Binary(array) => array.scalar(index),
        }
    }

    /// 取第 `index` 行标量（空值返回 `None`）。
    pub fn get(&self, index: usize) -> Option<Scalar> {
        let value = self.scalar(index);
        if value.is_null() { None } else { Some(value) }
    }

    /// 零拷贝切片。
    pub fn slice(&self, offset: usize, len: usize) -> Self {
        match self {
            Self::Bool(array) => Self::Bool(array.slice(offset, len)),
            Self::Int32(array) => Self::Int32(array.slice(offset, len)),
            Self::Int64(array) => Self::Int64(array.slice(offset, len)),
            Self::Float32(array) => Self::Float32(array.slice(offset, len)),
            Self::Float64(array) => Self::Float64(array.slice(offset, len)),
            Self::Utf8(array) => Self::Utf8(array.slice(offset, len)),
            Self::Binary(array) => Self::Binary(array.slice(offset, len)),
        }
    }

    /// 校验不变量。
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Bool(array) => array.validate(),
            Self::Int32(array) => array.validate(),
            Self::Int64(array) => array.validate(),
            Self::Float32(array) => array.validate(),
            Self::Float64(array) => array.validate(),
            Self::Utf8(array) => array.validate(),
            Self::Binary(array) => array.validate(),
        }
    }

    /// 底层缓冲字节数。
    pub fn memory_size(&self) -> usize {
        match self {
            Self::Bool(array) => array.memory_size(),
            Self::Int32(array) => array.memory_size(),
            Self::Int64(array) => array.memory_size(),
            Self::Float32(array) => array.memory_size(),
            Self::Float64(array) => array.memory_size(),
            Self::Utf8(array) => array.memory_size(),
            Self::Binary(array) => array.memory_size(),
        }
    }

    /// 是否与另一列共享底层缓冲。
    pub fn shares_buffers_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a.shares_buffers_with(b),
            (Self::Int32(a), Self::Int32(b)) => a.shares_buffers_with(b),
            (Self::Int64(a), Self::Int64(b)) => a.shares_buffers_with(b),
            (Self::Float32(a), Self::Float32(b)) => a.shares_buffers_with(b),
            (Self::Float64(a), Self::Float64(b)) => a.shares_buffers_with(b),
            (Self::Utf8(a), Self::Utf8(b)) => a.shares_buffers_with(b),
            (Self::Binary(a), Self::Binary(b)) => a.shares_buffers_with(b),
            _ => false,
        }
    }

    /// 拼接两个同类型列（生成新缓冲）。
    pub fn concat(&self, other: &Self) -> Result<Self> {
        if self.data_type() != other.data_type() {
            return Err(DataError::InvalidColumn(format!(
                "列类型不一致: {} vs {}",
                self.data_type().name(),
                other.data_type().name()
            )));
        }
        let mut builder = ColumnBuilder::new(self.data_type());
        for index in 0..self.len() {
            builder.push(&self.scalar(index))?;
        }
        for index in 0..other.len() {
            builder.push(&other.scalar(index))?;
        }
        builder.finish()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ColumnRepr {
    Bool {
        values: Bitmap,
        validity: Bitmap,
    },
    Int32 {
        values: Vec<i32>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    },
    Int64 {
        values: Vec<i64>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    },
    Float32 {
        values: Vec<f32>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    },
    Float64 {
        values: Vec<f64>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    },
    Utf8 {
        data: Vec<u8>,
        offsets: Vec<i32>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    },
    Binary {
        data: Vec<u8>,
        offsets: Vec<i32>,
        validity: Bitmap,
        offset: usize,
        len: usize,
    },
}

impl Serialize for Column {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let repr = match self {
            Self::Bool(array) => ColumnRepr::Bool {
                values: array.values().clone(),
                validity: array.validity().clone(),
            },
            Self::Int32(array) => ColumnRepr::Int32 {
                values: array.values_raw().to_vec(),
                validity: array.validity().clone(),
                offset: array.offset(),
                len: array.len(),
            },
            Self::Int64(array) => ColumnRepr::Int64 {
                values: array.values_raw().to_vec(),
                validity: array.validity().clone(),
                offset: array.offset(),
                len: array.len(),
            },
            Self::Float32(array) => ColumnRepr::Float32 {
                values: array.values_raw().to_vec(),
                validity: array.validity().clone(),
                offset: array.offset(),
                len: array.len(),
            },
            Self::Float64(array) => ColumnRepr::Float64 {
                values: array.values_raw().to_vec(),
                validity: array.validity().clone(),
                offset: array.offset(),
                len: array.len(),
            },
            Self::Utf8(array) => ColumnRepr::Utf8 {
                data: array.data_raw().to_vec(),
                offsets: array.offsets().to_vec(),
                validity: array.validity().clone(),
                offset: array.offset(),
                len: array.len(),
            },
            Self::Binary(array) => ColumnRepr::Binary {
                data: array.data_raw().to_vec(),
                offsets: array.offsets().to_vec(),
                validity: array.validity().clone(),
                offset: array.offset(),
                len: array.len(),
            },
        };
        repr.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Column {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let repr = ColumnRepr::deserialize(deserializer)?;
        let column = match repr {
            ColumnRepr::Bool { values, validity } => {
                Column::Bool(BooleanArray::new(values, validity).map_err(D::Error::custom)?)
            }
            ColumnRepr::Int32 {
                values,
                validity,
                offset,
                len,
            } => {
                let array = Int32Array {
                    values: Arc::from(values),
                    validity,
                    offset,
                    len,
                };
                array.validate().map_err(D::Error::custom)?;
                Column::Int32(array)
            }
            ColumnRepr::Int64 {
                values,
                validity,
                offset,
                len,
            } => {
                let array = Int64Array {
                    values: Arc::from(values),
                    validity,
                    offset,
                    len,
                };
                array.validate().map_err(D::Error::custom)?;
                Column::Int64(array)
            }
            ColumnRepr::Float32 {
                values,
                validity,
                offset,
                len,
            } => {
                let array = Float32Array {
                    values: Arc::from(values),
                    validity,
                    offset,
                    len,
                };
                array.validate().map_err(D::Error::custom)?;
                Column::Float32(array)
            }
            ColumnRepr::Float64 {
                values,
                validity,
                offset,
                len,
            } => {
                let array = Float64Array {
                    values: Arc::from(values),
                    validity,
                    offset,
                    len,
                };
                array.validate().map_err(D::Error::custom)?;
                Column::Float64(array)
            }
            ColumnRepr::Utf8 {
                data,
                offsets,
                validity,
                offset,
                len,
            } => {
                let array = StringArray {
                    inner: BytesArray {
                        data: Arc::from(data),
                        offsets: Arc::from(offsets),
                        validity,
                        offset,
                        len,
                    },
                };
                array.validate().map_err(D::Error::custom)?;
                Column::Utf8(array)
            }
            ColumnRepr::Binary {
                data,
                offsets,
                validity,
                offset,
                len,
            } => {
                let array = BinaryArray {
                    inner: BytesArray {
                        data: Arc::from(data),
                        offsets: Arc::from(offsets),
                        validity,
                        offset,
                        len,
                    },
                };
                array.validate().map_err(D::Error::custom)?;
                Column::Binary(array)
            }
        };
        Ok(column)
    }
}

// ---------------------------------------------------------------------------
// ColumnBuilder
// ---------------------------------------------------------------------------

/// 属性列构建器。
#[derive(Debug, Clone)]
pub enum ColumnBuilder {
    /// 布尔列构建器。
    Bool {
        /// 值位图。
        values: BitmapBuilder,
        /// 有效性位图。
        validity: BitmapBuilder,
        /// 行数。
        len: usize,
    },
    /// 32 位整数列构建器。
    Int32 {
        /// 值缓冲。
        values: Vec<i32>,
        /// 有效性位图。
        validity: BitmapBuilder,
        /// 行数。
        len: usize,
    },
    /// 64 位整数列构建器。
    Int64 {
        /// 值缓冲。
        values: Vec<i64>,
        /// 有效性位图。
        validity: BitmapBuilder,
        /// 行数。
        len: usize,
    },
    /// 32 位浮点列构建器。
    Float32 {
        /// 值缓冲。
        values: Vec<f32>,
        /// 有效性位图。
        validity: BitmapBuilder,
        /// 行数。
        len: usize,
    },
    /// 64 位浮点列构建器。
    Float64 {
        /// 值缓冲。
        values: Vec<f64>,
        /// 有效性位图。
        validity: BitmapBuilder,
        /// 行数。
        len: usize,
    },
    /// UTF-8 字符串列构建器。
    Utf8 {
        /// 字节数据。
        data: Vec<u8>,
        /// 字节偏移。
        offsets: Vec<i32>,
        /// 有效性位图。
        validity: BitmapBuilder,
        /// 行数。
        len: usize,
        /// 数据是否超过 i32 偏移上限。
        overflow: bool,
    },
    /// 二进制列构建器。
    Binary {
        /// 字节数据。
        data: Vec<u8>,
        /// 字节偏移。
        offsets: Vec<i32>,
        /// 有效性位图。
        validity: BitmapBuilder,
        /// 行数。
        len: usize,
        /// 数据是否超过 i32 偏移上限。
        overflow: bool,
    },
}

impl ColumnBuilder {
    /// 按类型创建空构建器。
    pub fn new(data_type: FieldType) -> Self {
        match data_type {
            FieldType::Bool => Self::Bool {
                values: BitmapBuilder::new(),
                validity: BitmapBuilder::new(),
                len: 0,
            },
            FieldType::Int32 => Self::Int32 {
                values: Vec::new(),
                validity: BitmapBuilder::new(),
                len: 0,
            },
            FieldType::Int64 => Self::Int64 {
                values: Vec::new(),
                validity: BitmapBuilder::new(),
                len: 0,
            },
            FieldType::Float32 => Self::Float32 {
                values: Vec::new(),
                validity: BitmapBuilder::new(),
                len: 0,
            },
            FieldType::Float64 => Self::Float64 {
                values: Vec::new(),
                validity: BitmapBuilder::new(),
                len: 0,
            },
            FieldType::Utf8 => Self::Utf8 {
                data: Vec::new(),
                offsets: vec![0],
                validity: BitmapBuilder::new(),
                len: 0,
                overflow: false,
            },
            FieldType::Binary => Self::Binary {
                data: Vec::new(),
                offsets: vec![0],
                validity: BitmapBuilder::new(),
                len: 0,
                overflow: false,
            },
        }
    }

    /// 列类型。
    pub fn data_type(&self) -> FieldType {
        match self {
            Self::Bool { .. } => FieldType::Bool,
            Self::Int32 { .. } => FieldType::Int32,
            Self::Int64 { .. } => FieldType::Int64,
            Self::Float32 { .. } => FieldType::Float32,
            Self::Float64 { .. } => FieldType::Float64,
            Self::Utf8 { .. } => FieldType::Utf8,
            Self::Binary { .. } => FieldType::Binary,
        }
    }

    /// 已追加行数。
    pub fn len(&self) -> usize {
        match self {
            Self::Bool { len, .. }
            | Self::Int32 { len, .. }
            | Self::Int64 { len, .. }
            | Self::Float32 { len, .. }
            | Self::Float64 { len, .. }
            | Self::Utf8 { len, .. }
            | Self::Binary { len, .. } => *len,
        }
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 追加空值。
    pub fn push_null(&mut self) {
        match self {
            Self::Bool {
                values,
                validity,
                len,
            } => {
                values.push(false);
                validity.push(false);
                *len += 1;
            }
            Self::Int32 {
                values,
                validity,
                len,
            } => {
                values.push(0);
                validity.push(false);
                *len += 1;
            }
            Self::Int64 {
                values,
                validity,
                len,
            } => {
                values.push(0);
                validity.push(false);
                *len += 1;
            }
            Self::Float32 {
                values,
                validity,
                len,
            } => {
                values.push(0.0);
                validity.push(false);
                *len += 1;
            }
            Self::Float64 {
                values,
                validity,
                len,
            } => {
                values.push(0.0);
                validity.push(false);
                *len += 1;
            }
            Self::Utf8 {
                offsets,
                validity,
                len,
                ..
            }
            | Self::Binary {
                offsets,
                validity,
                len,
                ..
            } => {
                let current = *offsets.last().unwrap_or(&0);
                offsets.push(current);
                validity.push(false);
                *len += 1;
            }
        }
    }

    /// 追加标量（`Scalar::Null` 追加空值；类型不匹配报错）。
    pub fn push(&mut self, value: &Scalar) -> Result<()> {
        if value.is_null() {
            self.push_null();
            return Ok(());
        }
        match (self, value) {
            (
                Self::Bool {
                    values,
                    validity,
                    len,
                },
                Scalar::Bool(value),
            ) => {
                values.push(*value);
                validity.push(true);
                *len += 1;
                Ok(())
            }
            (
                Self::Int32 {
                    values,
                    validity,
                    len,
                },
                Scalar::Int32(value),
            ) => {
                values.push(*value);
                validity.push(true);
                *len += 1;
                Ok(())
            }
            (
                Self::Int64 {
                    values,
                    validity,
                    len,
                },
                Scalar::Int64(value),
            ) => {
                values.push(*value);
                validity.push(true);
                *len += 1;
                Ok(())
            }
            (
                Self::Float32 {
                    values,
                    validity,
                    len,
                },
                Scalar::Float32(value),
            ) => {
                values.push(*value);
                validity.push(true);
                *len += 1;
                Ok(())
            }
            (
                Self::Float64 {
                    values,
                    validity,
                    len,
                },
                Scalar::Float64(value),
            ) => {
                values.push(*value);
                validity.push(true);
                *len += 1;
                Ok(())
            }
            (
                Self::Utf8 {
                    data,
                    offsets,
                    validity,
                    len,
                    overflow,
                },
                Scalar::Utf8(value),
            ) => {
                data.extend_from_slice(value.as_bytes());
                if data.len() > i32::MAX as usize {
                    *overflow = true;
                    offsets.push(i32::MAX);
                } else {
                    offsets.push(data.len() as i32);
                }
                validity.push(true);
                *len += 1;
                Ok(())
            }
            (
                Self::Binary {
                    data,
                    offsets,
                    validity,
                    len,
                    overflow,
                },
                Scalar::Binary(value),
            ) => {
                data.extend_from_slice(value);
                if data.len() > i32::MAX as usize {
                    *overflow = true;
                    offsets.push(i32::MAX);
                } else {
                    offsets.push(data.len() as i32);
                }
                validity.push(true);
                *len += 1;
                Ok(())
            }
            (builder, other) => Err(DataError::InvalidColumn(format!(
                "列类型 {} 不能接受标量类型 {:?}",
                builder.data_type().name(),
                other.data_type().map(FieldType::name)
            ))),
        }
    }

    /// 完成构造。
    pub fn finish(self) -> Result<Column> {
        match self {
            Self::Bool {
                values, validity, ..
            } => Ok(Column::Bool(BooleanArray::new(
                values.finish(),
                validity.finish(),
            )?)),
            Self::Int32 {
                values,
                validity,
                len,
            } => {
                let array = Int32Array {
                    values: Arc::from(values),
                    validity: validity.finish(),
                    offset: 0,
                    len,
                };
                array.validate()?;
                Ok(Column::Int32(array))
            }
            Self::Int64 {
                values,
                validity,
                len,
            } => {
                let array = Int64Array {
                    values: Arc::from(values),
                    validity: validity.finish(),
                    offset: 0,
                    len,
                };
                array.validate()?;
                Ok(Column::Int64(array))
            }
            Self::Float32 {
                values,
                validity,
                len,
            } => {
                let array = Float32Array {
                    values: Arc::from(values),
                    validity: validity.finish(),
                    offset: 0,
                    len,
                };
                array.validate()?;
                Ok(Column::Float32(array))
            }
            Self::Float64 {
                values,
                validity,
                len,
            } => {
                let array = Float64Array {
                    values: Arc::from(values),
                    validity: validity.finish(),
                    offset: 0,
                    len,
                };
                array.validate()?;
                Ok(Column::Float64(array))
            }
            Self::Utf8 {
                data,
                offsets,
                validity,
                len,
                overflow,
            } => {
                if overflow {
                    return Err(DataError::InvalidColumn(
                        "字符串列数据超过 i32 偏移上限".to_string(),
                    ));
                }
                let array = StringArray {
                    inner: BytesArray {
                        data: Arc::from(data),
                        offsets: Arc::from(offsets),
                        validity: validity.finish(),
                        offset: 0,
                        len,
                    },
                };
                array.validate()?;
                Ok(Column::Utf8(array))
            }
            Self::Binary {
                data,
                offsets,
                validity,
                len,
                overflow,
            } => {
                if overflow {
                    return Err(DataError::InvalidColumn(
                        "二进制列数据超过 i32 偏移上限".to_string(),
                    ));
                }
                let array = BinaryArray {
                    inner: BytesArray {
                        data: Arc::from(data),
                        offsets: Arc::from(offsets),
                        validity: validity.finish(),
                        offset: 0,
                        len,
                    },
                };
                array.validate()?;
                Ok(Column::Binary(array))
            }
        }
    }
}
