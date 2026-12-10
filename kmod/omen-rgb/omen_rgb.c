// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * omen_rgb - keyboard lighting for HP OMEN / Victus laptops.
 *
 * Lighting-only companion to the stock hp-wmi driver. It never touches
 * thermal, fan or power settings. It talks to the same HP BIOS WMI method
 * (legacy GUID API, no exclusive binding) so it coexists with hp_wmi.
 *
 * sysfs: /sys/devices/platform/omen-rgb/
 *   keyboard_type  (ro) raw firmware keyboard type byte
 *   zone_count     (ro) 0, 1 or 4
 *   zone_colors    (rw) "RRGGBB RRGGBB RRGGBB RRGGBB" in firmware zone order
 *                       (zone0 right, zone1 middle, zone2 left, zone3 WASD)
 *   backlight      (rw) 0 / 1
 *   color_table    (ro) hex dump of the full 128-byte firmware table (debug)
 */
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/acpi.h>
#include <linux/wmi.h>
#include <linux/mutex.h>
#include <linux/slab.h>
#if __has_include(<linux/hex.h>)
#include <linux/hex.h>
#endif

#define HPWMI_BIOS_GUID "5FB7F034-2C63-45E9-BE91-3D44E2C707E4"
#define HPWMI_GM	0x20008
#define HPWMI_LIGHT	0x20009

#define Q_KBD_TYPE	0x2B
#define Q_COLOR_GET	0x02
#define Q_COLOR_SET	0x03
#define Q_BRIGHT_GET	0x04
#define Q_BRIGHT_SET	0x05

#define BL_ON		0xE4
#define BL_OFF		0x64

#define TABLE_SIZE	128
#define RGB_OFFSET	25
#define MAX_ZONES	4

struct bios_args {
	u32 signature;
	u32 command;
	u32 commandtype;
	u32 datasize;
	u8 data[TABLE_SIZE];
};

struct bios_return {
	u32 sigpass;
	u32 return_code;
};

static DEFINE_MUTEX(lock);
static struct platform_device *pdev;
static u8 kbd_type;
static int zones;
/* Cached firmware colour table: writes only SET (one firmware call per
 * frame instead of GET+SET). Refreshed on every read of the attributes. */
static u8 table[TABLE_SIZE];
static bool table_valid;

static int outsize_to_mid(int outsize)
{
	switch (outsize) {
	case 0: return 1;
	case 4: return 2;
	case 128: return 3;
	case 1024: return 4;
	case 4096: return 5;
	}
	return -EINVAL;
}

static int query(u32 command, u32 q, u8 *buf, int insize, int outsize)
{
	struct acpi_buffer in, out = { ACPI_ALLOCATE_BUFFER, NULL };
	struct bios_args *args;
	struct bios_return *ret_hdr;
	union acpi_object *obj;
	int mid = outsize_to_mid(outsize);
	int ret, n;

	if (mid < 0 || insize > TABLE_SIZE)
		return -EINVAL;

	args = kzalloc(sizeof(*args), GFP_KERNEL);
	if (!args)
		return -ENOMEM;
	args->signature = 0x55434553;
	args->command = command;
	args->commandtype = q;
	args->datasize = insize;
	if (insize)
		memcpy(args->data, buf, insize);
	in.length = sizeof(*args);
	in.pointer = args;

	ret = wmi_evaluate_method(HPWMI_BIOS_GUID, 0, mid, &in, &out);
	kfree(args);
	if (ACPI_FAILURE(ret))
		return -EIO;

	obj = out.pointer;
	if (!obj || obj->type != ACPI_TYPE_BUFFER ||
	    obj->buffer.length < sizeof(*ret_hdr)) {
		kfree(obj);
		return -EINVAL;
	}
	ret_hdr = (struct bios_return *)obj->buffer.pointer;
	ret = ret_hdr->return_code;
	if (ret) {
		kfree(obj);
		pr_debug("omen_rgb: cmd 0x%x q 0x%x fw error 0x%x\n", command, q, ret);
		return -EIO;
	}
	if (outsize) {
		n = min_t(int, outsize, obj->buffer.length - sizeof(*ret_hdr));
		memset(buf, 0, outsize);
		memcpy(buf, obj->buffer.pointer + sizeof(*ret_hdr), n);
	}
	kfree(obj);
	return 0;
}

static ssize_t keyboard_type_show(struct device *d, struct device_attribute *a, char *b)
{
	return sysfs_emit(b, "%u\n", kbd_type);
}
static DEVICE_ATTR_RO(keyboard_type);

static ssize_t zone_count_show(struct device *d, struct device_attribute *a, char *b)
{
	return sysfs_emit(b, "%d\n", zones);
}
static DEVICE_ATTR_RO(zone_count);

static ssize_t color_table_show(struct device *d, struct device_attribute *a, char *b)
{
	u8 t[TABLE_SIZE] = { 0 };
	int ret, i, len = 0;

	mutex_lock(&lock);
	ret = query(HPWMI_LIGHT, Q_COLOR_GET, t, TABLE_SIZE, TABLE_SIZE);
	mutex_unlock(&lock);
	if (ret)
		return ret;
	for (i = 0; i < TABLE_SIZE; i++)
		len += sysfs_emit_at(b, len, "%02x%c", t[i], (i % 16 == 15) ? '\n' : ' ');
	return len;
}
static DEVICE_ATTR_RO(color_table);

static ssize_t zone_colors_show(struct device *d, struct device_attribute *a, char *b)
{
	u8 t[TABLE_SIZE] = { 0 };
	int ret, i, len = 0;

	if (!zones)
		return -ENODEV;
	mutex_lock(&lock);
	ret = query(HPWMI_LIGHT, Q_COLOR_GET, t, TABLE_SIZE, TABLE_SIZE);
	if (!ret) {
		memcpy(table, t, TABLE_SIZE);
		table_valid = true;
	}
	mutex_unlock(&lock);
	if (ret)
		return ret;
	for (i = 0; i < zones; i++) {
		u8 *p = &t[RGB_OFFSET + 3 * i];
		len += sysfs_emit_at(b, len, "%02x%02x%02x%c", p[0], p[1], p[2],
				     i == zones - 1 ? '\n' : ' ');
	}
	return len;
}

static ssize_t zone_colors_store(struct device *d, struct device_attribute *a,
				 const char *b, size_t count)
{
	u8 t[TABLE_SIZE] = { 0 }, rgb[MAX_ZONES][3];
	const char *p = b;
	int i, ret = 0;

	if (!zones)
		return -ENODEV;
	for (i = 0; i < zones; i++) {
		p = skip_spaces(p);
		if (hex2bin(rgb[i], p, 3))
			return -EINVAL;
		p += 6;
	}

	mutex_lock(&lock);
	if (!table_valid) {
		ret = query(HPWMI_LIGHT, Q_COLOR_GET, table, TABLE_SIZE, TABLE_SIZE);
		table_valid = !ret;
	}
	if (!ret) {
		/* Update the cache with what we send. query() overwrites its
		 * buffer with the firmware's reply, so send a scratch copy and
		 * never cache the reply. */
		for (i = 0; i < zones; i++)
			memcpy(&table[RGB_OFFSET + 3 * i], rgb[i], 3);
		memcpy(t, table, TABLE_SIZE);
		ret = query(HPWMI_LIGHT, Q_COLOR_SET, t, TABLE_SIZE, TABLE_SIZE);
		if (ret)
			table_valid = false;
	}
	mutex_unlock(&lock);
	return ret ? ret : count;
}
static DEVICE_ATTR_RW(zone_colors);

static ssize_t backlight_show(struct device *d, struct device_attribute *a, char *b)
{
	u8 v[4] = { 0 };
	int ret;

	mutex_lock(&lock);
	ret = query(HPWMI_LIGHT, Q_BRIGHT_GET, v, 4, 4);
	mutex_unlock(&lock);
	if (ret)
		return ret;
	return sysfs_emit(b, "%d\n", v[0] == BL_ON);
}

static ssize_t backlight_store(struct device *d, struct device_attribute *a,
			       const char *b, size_t count)
{
	u8 v[4] = { 0 };
	bool on;
	int ret;

	if (kstrtobool(b, &on))
		return -EINVAL;
	v[0] = on ? BL_ON : BL_OFF;
	mutex_lock(&lock);
	ret = query(HPWMI_LIGHT, Q_BRIGHT_SET, v, 4, 0);
	mutex_unlock(&lock);
	return ret ? ret : count;
}
static DEVICE_ATTR_RW(backlight);

static struct attribute *omen_rgb_attrs[] = {
	&dev_attr_keyboard_type.attr,
	&dev_attr_zone_count.attr,
	&dev_attr_zone_colors.attr,
	&dev_attr_backlight.attr,
	&dev_attr_color_table.attr,
	NULL,
};
ATTRIBUTE_GROUPS(omen_rgb);

static int __init omen_rgb_init(void)
{
	u8 v[4] = { 0 };
	int ret;

	if (!wmi_has_guid(HPWMI_BIOS_GUID))
		return -ENODEV;

	ret = query(HPWMI_GM, Q_KBD_TYPE, v, 4, 4);
	if (ret) {
		pr_info("omen_rgb: keyboard type query failed (%d)\n", ret);
		return -ENODEV;
	}
	kbd_type = v[0];
	/* v10 upstream mapping: 1,2 = four-zone; 4,5 = single-zone */
	switch (kbd_type) {
	case 1: case 2: zones = 4; break;
	case 4: case 5: zones = 1; break;
	default: zones = 0;
	}
	pr_info("omen_rgb: keyboard type %u, %d zone(s)\n", kbd_type, zones);

	/* Attributes are attached before the device is announced, so userspace
	 * never sees a half-initialised device. */
	pdev = platform_device_alloc("omen-rgb", PLATFORM_DEVID_NONE);
	if (!pdev)
		return -ENOMEM;
	pdev->dev.groups = omen_rgb_groups;
	ret = platform_device_add(pdev);
	if (ret) {
		platform_device_put(pdev);
		return ret;
	}
	return 0;
}

static void __exit omen_rgb_exit(void)
{
	platform_device_unregister(pdev);
}

module_init(omen_rgb_init);
module_exit(omen_rgb_exit);
MODULE_DESCRIPTION("HP OMEN keyboard lighting (lighting only, no thermal control)");
MODULE_LICENSE("GPL");
MODULE_ALIAS("wmi:5FB7F034-2C63-45E9-BE91-3D44E2C707E4");
