# ensure vfio-pci is enabled
sudo modprobe vfio-pci

# I219-V PCI details 
DEVICE="0000:00:1f.6"
VENDOR_ID="8086"
DEVICE_ID="15b8"

# this will unbind the kernel driver
echo "$DEVICE" | sudo tee /sys/bus/pci/devices/$DEVICE/driver/unbind

# We need to tell vfio-pci to manage this device
echo "$VENDOR_ID $DEVICE_ID" | sudo tee /sys/bus/pci/drivers/vfio-pci/new_id

# We can check with this command
lspci -k -s $DEVICE
