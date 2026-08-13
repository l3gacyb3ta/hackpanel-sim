//! USB descriptor construction, including the BOS + MS OS 2.0 descriptors that
//! make Windows bind WinUSB to the device without an .inf file.

/// Descriptor types.
pub const DESC_DEVICE: u8 = 1;
pub const DESC_CONFIGURATION: u8 = 2;
pub const DESC_STRING: u8 = 3;
pub const DESC_INTERFACE: u8 = 4;
pub const DESC_ENDPOINT: u8 = 5;
pub const DESC_BOS: u8 = 0x0F;
pub const DESC_DEVICE_CAPABILITY: u8 = 0x10;

/// `{D8DD60DF-4589-4CC7-9CD2-659D9E648A9F}`, the platform capability UUID that
/// tells Windows a MS OS 2.0 descriptor set is available.
const MS_OS_20_PLATFORM_UUID: [u8; 16] = [
    0xDF, 0x60, 0xDD, 0xD8, 0x89, 0x45, 0xC7, 0x4C, 0x9C, 0xD2, 0x65, 0x9D, 0x9E, 0x64, 0x8A, 0x9F,
];

/// Windows 8.1 and later.
const MS_OS_20_WINDOWS_VERSION: u32 = 0x0603_0000;

/// Everything the descriptors are generated from. Editable at runtime from the
/// simulator's config panel.
#[derive(Debug, Clone)]
pub struct DeviceSpec {
    pub vendor_id: u16,
    pub product_id: u16,
    pub device_version: u16,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    pub interface_name: String,
    /// Endpoint address of the interrupt IN endpoint, e.g. `0x81`.
    pub interrupt_endpoint: u8,
    pub interrupt_max_packet: u16,
    /// `bInterval`, in frames for a full-speed device.
    pub interrupt_interval: u8,
    /// `bRequest` Windows uses to fetch the MS OS 2.0 descriptor set.
    pub ms_os_vendor_code: u8,
    /// Device interface GUID handed to Windows, so a WinUSB app can find the
    /// device by interface class instead of by VID/PID.
    pub device_interface_guid: String,
}

impl Default for DeviceSpec {
    fn default() -> Self {
        DeviceSpec {
            // pid.codes VID; 0xC0DE is this project's allocation for the simulator.
            vendor_id: 0x1209,
            product_id: 0xC0DE,
            device_version: 0x0100,
            manufacturer: "Hack Club".into(),
            product: "HackPanel".into(),
            serial: "HACKPANEL-0001".into(),
            interface_name: "HackPanel Control".into(),
            interrupt_endpoint: 0x81,
            interrupt_max_packet: 8,
            interrupt_interval: 8,
            ms_os_vendor_code: 0x20,
            device_interface_guid: "{5A9B1C3E-7D42-4B8A-9F6E-2C1D0E8B4A73}".into(),
        }
    }
}

pub const STRING_INDEX_MANUFACTURER: u8 = 1;
pub const STRING_INDEX_PRODUCT: u8 = 2;
pub const STRING_INDEX_SERIAL: u8 = 3;
pub const STRING_INDEX_INTERFACE: u8 = 4;

impl DeviceSpec {
    /// bcdUSB 2.1, which is the minimum for a device that offers a BOS
    /// descriptor — and the BOS descriptor is what carries the WinUSB hint.
    pub const BCD_USB: u16 = 0x0210;

    pub fn device_descriptor(&self) -> Vec<u8> {
        let mut d = Vec::with_capacity(18);
        d.push(18);
        d.push(DESC_DEVICE);
        d.extend_from_slice(&Self::BCD_USB.to_le_bytes());
        d.push(0x00); // bDeviceClass: defined at interface level
        d.push(0x00); // bDeviceSubClass
        d.push(0x00); // bDeviceProtocol
        d.push(64); // bMaxPacketSize0
        d.extend_from_slice(&self.vendor_id.to_le_bytes());
        d.extend_from_slice(&self.product_id.to_le_bytes());
        d.extend_from_slice(&self.device_version.to_le_bytes());
        d.push(STRING_INDEX_MANUFACTURER);
        d.push(STRING_INDEX_PRODUCT);
        d.push(STRING_INDEX_SERIAL);
        d.push(1); // bNumConfigurations
        d
    }

    /// Configuration descriptor with its interface and endpoint tail.
    pub fn configuration_descriptor(&self) -> Vec<u8> {
        let total: u16 = 9 + 9 + 7;
        let mut d = Vec::with_capacity(total as usize);
        // Configuration
        d.push(9);
        d.push(DESC_CONFIGURATION);
        d.extend_from_slice(&total.to_le_bytes());
        d.push(1); // bNumInterfaces
        d.push(1); // bConfigurationValue
        d.push(0); // iConfiguration
        d.push(0x80); // bmAttributes: bus powered
        d.push(50); // bMaxPower: 100 mA
        // Interface
        d.push(9);
        d.push(DESC_INTERFACE);
        d.push(0); // bInterfaceNumber
        d.push(0); // bAlternateSetting
        d.push(1); // bNumEndpoints
        d.push(0xFF); // vendor specific
        d.push(0x00);
        d.push(0x00);
        d.push(STRING_INDEX_INTERFACE);
        // Interrupt IN endpoint
        d.push(7);
        d.push(DESC_ENDPOINT);
        d.push(self.interrupt_endpoint);
        d.push(0x03); // interrupt
        d.extend_from_slice(&self.interrupt_max_packet.to_le_bytes());
        d.push(self.interrupt_interval);
        d
    }

    /// String descriptor at `index`; index 0 is the supported-language list.
    pub fn string_descriptor(&self, index: u8) -> Option<Vec<u8>> {
        if index == 0 {
            return Some(vec![4, DESC_STRING, 0x09, 0x04]); // en-US
        }
        let s = match index {
            STRING_INDEX_MANUFACTURER => &self.manufacturer,
            STRING_INDEX_PRODUCT => &self.product,
            STRING_INDEX_SERIAL => &self.serial,
            STRING_INDEX_INTERFACE => &self.interface_name,
            _ => return None,
        };
        let utf16: Vec<u16> = s.encode_utf16().collect();
        let len = 2 + utf16.len() * 2;
        if len > 255 {
            return None;
        }
        let mut d = Vec::with_capacity(len);
        d.push(len as u8);
        d.push(DESC_STRING);
        for unit in utf16 {
            d.extend_from_slice(&unit.to_le_bytes());
        }
        Some(d)
    }

    /// Binary Object Store: one platform capability pointing at the MS OS 2.0
    /// descriptor set below.
    pub fn bos_descriptor(&self) -> Vec<u8> {
        let cap_len: u8 = 28;
        let total: u16 = 5 + cap_len as u16;
        let mut d = Vec::with_capacity(total as usize);
        d.push(5);
        d.push(DESC_BOS);
        d.extend_from_slice(&total.to_le_bytes());
        d.push(1); // bNumDeviceCaps

        d.push(cap_len);
        d.push(DESC_DEVICE_CAPABILITY);
        d.push(0x05); // PLATFORM
        d.push(0x00); // bReserved
        d.extend_from_slice(&MS_OS_20_PLATFORM_UUID);
        d.extend_from_slice(&MS_OS_20_WINDOWS_VERSION.to_le_bytes());
        d.extend_from_slice(&(self.ms_os_20_descriptor_set().len() as u16).to_le_bytes());
        d.push(self.ms_os_vendor_code);
        d.push(0x00); // bAltEnumCode
        d
    }

    /// MS OS 2.0 descriptor set: "bind WinUSB to interface 0, and expose it
    /// under this device interface GUID".
    pub fn ms_os_20_descriptor_set(&self) -> Vec<u8> {
        // Innermost first, so each enclosing subset can state its own length.
        let mut compatible_id = Vec::with_capacity(20);
        compatible_id.extend_from_slice(&20u16.to_le_bytes());
        compatible_id.extend_from_slice(&0x0003u16.to_le_bytes()); // FEATURE_COMPATIBLE_ID
        compatible_id.extend_from_slice(b"WINUSB\0\0");
        compatible_id.extend_from_slice(&[0u8; 8]); // no sub-compatible ID

        let name = utf16z("DeviceInterfaceGUIDs");
        // REG_MULTI_SZ: the list is terminated by an extra NUL.
        let mut data = utf16z(&self.device_interface_guid);
        data.extend_from_slice(&[0, 0]);
        let prop_len = (10 + name.len() + data.len()) as u16;
        let mut property = Vec::with_capacity(prop_len as usize);
        property.extend_from_slice(&prop_len.to_le_bytes());
        property.extend_from_slice(&0x0004u16.to_le_bytes()); // FEATURE_REG_PROPERTY
        property.extend_from_slice(&0x0007u16.to_le_bytes()); // REG_MULTI_SZ
        property.extend_from_slice(&(name.len() as u16).to_le_bytes());
        property.extend_from_slice(&name);
        property.extend_from_slice(&(data.len() as u16).to_le_bytes());
        property.extend_from_slice(&data);

        let function_len = (8 + compatible_id.len() + property.len()) as u16;
        let mut function = Vec::with_capacity(function_len as usize);
        function.extend_from_slice(&8u16.to_le_bytes());
        function.extend_from_slice(&0x0002u16.to_le_bytes()); // SUBSET_HEADER_FUNCTION
        function.push(0); // bFirstInterface
        function.push(0); // bReserved
        function.extend_from_slice(&function_len.to_le_bytes());
        function.extend_from_slice(&compatible_id);
        function.extend_from_slice(&property);

        let config_len = (8 + function.len()) as u16;
        let mut config = Vec::with_capacity(config_len as usize);
        config.extend_from_slice(&8u16.to_le_bytes());
        config.extend_from_slice(&0x0001u16.to_le_bytes()); // SUBSET_HEADER_CONFIGURATION
        config.push(0); // bConfigurationValue as a zero-based index
        config.push(0); // bReserved
        config.extend_from_slice(&config_len.to_le_bytes());
        config.extend_from_slice(&function);

        let total_len = (10 + config.len()) as u16;
        let mut set = Vec::with_capacity(total_len as usize);
        set.extend_from_slice(&10u16.to_le_bytes());
        set.extend_from_slice(&0x0000u16.to_le_bytes()); // SET_HEADER_DESCRIPTOR
        set.extend_from_slice(&MS_OS_20_WINDOWS_VERSION.to_le_bytes());
        set.extend_from_slice(&total_len.to_le_bytes());
        set.extend_from_slice(&config);
        set
    }
}

/// UTF-16LE encode with a trailing NUL unit.
fn utf16z(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2 + 2);
    for unit in s.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_lengths_are_self_consistent() {
        let spec = DeviceSpec::default();
        let dev = spec.device_descriptor();
        assert_eq!(dev.len(), 18);
        assert_eq!(dev[0] as usize, dev.len());

        let cfg = spec.configuration_descriptor();
        assert_eq!(cfg.len(), 25);
        assert_eq!(u16::from_le_bytes([cfg[2], cfg[3]]) as usize, cfg.len());

        let bos = spec.bos_descriptor();
        assert_eq!(bos.len(), 33);
        assert_eq!(u16::from_le_bytes([bos[2], bos[3]]) as usize, bos.len());
    }

    #[test]
    fn ms_os_20_set_declares_its_own_total_length() {
        let spec = DeviceSpec::default();
        let set = spec.ms_os_20_descriptor_set();
        let declared = u16::from_le_bytes([set[8], set[9]]) as usize;
        assert_eq!(declared, set.len());
        // The BOS descriptor must advertise the same number.
        let bos = spec.bos_descriptor();
        // 5-byte BOS header, then 4 bytes of capability header, 16 of UUID and
        // 4 of dwWindowsVersion before the total-length field.
        let advertised = u16::from_le_bytes([bos[29], bos[30]]) as usize;
        assert_eq!(advertised, set.len());
        assert!(set.windows(6).any(|w| w == b"WINUSB"));
    }

    #[test]
    fn nested_subset_lengths_add_up() {
        let set = DeviceSpec::default().ms_os_20_descriptor_set();
        let config_len = u16::from_le_bytes([set[16], set[17]]) as usize;
        assert_eq!(config_len, set.len() - 10);
        let function_len = u16::from_le_bytes([set[24], set[25]]) as usize;
        assert_eq!(function_len, config_len - 8);
    }

    #[test]
    fn strings_are_utf16_with_a_length_prefix() {
        let spec = DeviceSpec::default();
        let s = spec.string_descriptor(STRING_INDEX_PRODUCT).unwrap();
        assert_eq!(s[0] as usize, s.len());
        assert_eq!(s[1], DESC_STRING);
        assert_eq!(s.len(), 2 + "HackPanel".len() * 2);
        assert_eq!(spec.string_descriptor(0).unwrap(), vec![4, DESC_STRING, 0x09, 0x04]);
        assert!(spec.string_descriptor(9).is_none());
    }
}
