use std::str::FromStr;

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum InferenceDevice {
  #[default]
  Cpu,
  Cuda(usize),
  CoreMl,
  DirectMl(usize),
  OpenVino,
  Xnnpack,
  TensorRt(usize),
  Rocm(usize),
}

impl FromStr for InferenceDevice {
  type Err = String;

  fn from_str(value: &str) -> Result<Self, Self::Err> {
    let value = value.to_lowercase();
    if let Some(index) = parse_indexed_device(&value, "cuda") {
      return index.map(Self::Cuda);
    }
    if let Some(index) = parse_indexed_device(&value, "directml") {
      return index.map(Self::DirectMl);
    }
    if let Some(index) = parse_indexed_device(&value, "tensorrt") {
      return index.map(Self::TensorRt);
    }
    if let Some(index) = parse_indexed_device(&value, "rocm") {
      return index.map(Self::Rocm);
    }
    match value.as_str() {
      "cpu" => Ok(Self::Cpu),
      "coreml" => Ok(Self::CoreMl),
      "openvino" => Ok(Self::OpenVino),
      "xnnpack" => Ok(Self::Xnnpack),
      _ => Err(format!("unknown inference device: {value}")),
    }
  }
}

impl From<InferenceDevice> for ultralytics_inference::Device {
  fn from(value: InferenceDevice) -> Self {
    match value {
      InferenceDevice::Cpu => Self::Cpu,
      InferenceDevice::Cuda(index) => Self::Cuda(index),
      InferenceDevice::CoreMl => Self::CoreMl,
      InferenceDevice::DirectMl(index) => Self::DirectMl(index),
      InferenceDevice::OpenVino => Self::OpenVino,
      InferenceDevice::Xnnpack => Self::Xnnpack,
      InferenceDevice::TensorRt(index) => Self::TensorRt(index),
      InferenceDevice::Rocm(index) => Self::Rocm(index),
    }
  }
}

fn parse_indexed_device(value: &str, provider: &str) -> Option<Result<usize, String>> {
  if value == provider {
    return Some(Ok(0));
  }
  let rest = value.strip_prefix(provider)?;
  let Some(index) = rest.strip_prefix(':') else {
    return Some(Err(format!("malformed {provider} device spec: {value}")));
  };
  if index.is_empty() {
    return Some(Err(format!("{provider} device index must not be empty")));
  }
  Some(index.parse::<usize>().map_err(|_| format!("invalid {provider} device index: {index}")))
}

#[cfg(test)]
#[path = "device_test.rs"]
mod tests;
