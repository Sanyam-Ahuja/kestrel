// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * omen_power - CPU PL1/PL2 through HP's firmware WMI interface.
 *
 * Uses the same firmware call stock hp-wmi uses on power-source changes
 * (HPWMI_GM 0x20008, query 0x29, struct {pl1, pl2, pl4, concurrent}),
 * but lets userspace choose the values. Temperature limits are never
 * touched; the firmware/SMU keep enforcing them.
 *
 * sysfs: /sys/devices/platform/omen-power/cpu_pl  (rw)
 *   write "PL1 PL2" in watts (5..PL_MAX, PL1 <= PL2), or "default"
 *   read: last value written ("default" until then)
 */
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/acpi.h>
#include <linux/wmi.h>
#include <linux/mutex.h>
#include <linux/slab.h>
#include <linux/dmi.h>

#define HPWMI_BIOS_GUID "5FB7F034-2C63-45E9-BE91-3D44E2C707E4"
#define HPWMI_GM	0x20008
#define Q_SET_PL	0x29
#define PL_DEFAULT	0x00
#define PL_NO_CHANGE	0xFF
#define PL_MAX		90

struct bios_args {
	u32 signature;
	u32 command;
	u32 commandtype;
	u32 datasize;
	u8 data[128];
};

struct bios_return {
	u32 sigpass;
	u32 return_code;
};

/*
 * Boards on which the stock hp-wmi driver itself issues this firmware call
 * (its hp_wmi_feature_boards list). Other HP machines are refused unless the
 * user passes force=1.
 */
static const char * const boards[] = {
	"8A3D", "8B2F", "8BBE", "8BD4", "8BD5", "8C99", "8C9C", "8DE1",
	"8BAA", "8BA9", "8BAB", "8BC2", "8BCA", "8BCD", "8C76", "8C77", "8C78",
};
static bool force;
module_param(force, bool, 0444);
MODULE_PARM_DESC(force, "Load on boards not known to support the PL1/PL2 call");

static DEFINE_MUTEX(lock);
static struct platform_device *pdev;
static int cur_pl1 = -1, cur_pl2 = -1;	/* -1 = default */

static int set_pl(u8 pl1, u8 pl2)
{
	struct acpi_buffer in, out = { ACPI_ALLOCATE_BUFFER, NULL };
	struct bios_args *args;
	union acpi_object *obj;
	int ret;

	args = kzalloc(sizeof(*args), GFP_KERNEL);
	if (!args)
		return -ENOMEM;
	args->signature = 0x55434553;
	args->command = HPWMI_GM;
	args->commandtype = Q_SET_PL;
	args->datasize = 4;
	args->data[0] = pl1;
	args->data[1] = pl2;
	args->data[2] = PL_NO_CHANGE;	/* PL4 */
	args->data[3] = PL_NO_CHANGE;	/* CPU+GPU concurrent limit */
	in.length = sizeof(*args);
	in.pointer = args;

	ret = wmi_evaluate_method(HPWMI_BIOS_GUID, 0, 1 /* outsize 0 */, &in, &out);
	kfree(args);
	if (ACPI_FAILURE(ret))
		return -EIO;
	obj = out.pointer;
	ret = 0;
	if (!obj || obj->type != ACPI_TYPE_BUFFER || obj->buffer.length < sizeof(struct bios_return))
		ret = -EINVAL;
	else if (((struct bios_return *)obj->buffer.pointer)->return_code)
		ret = -EIO;
	kfree(obj);
	return ret;
}

static ssize_t cpu_pl_show(struct device *d, struct device_attribute *a, char *b)
{
	if (cur_pl1 < 0)
		return sysfs_emit(b, "default\n");
	return sysfs_emit(b, "%d %d\n", cur_pl1, cur_pl2);
}

static ssize_t cpu_pl_store(struct device *d, struct device_attribute *a,
			    const char *b, size_t count)
{
	unsigned int pl1, pl2;
	int ret;

	mutex_lock(&lock);
	if (sysfs_streq(b, "default")) {
		ret = set_pl(PL_DEFAULT, PL_DEFAULT);
		if (!ret)
			cur_pl1 = cur_pl2 = -1;
	} else if (sscanf(b, "%u %u", &pl1, &pl2) == 2 &&
		   pl1 >= 5 && pl2 >= pl1 && pl2 <= PL_MAX) {
		ret = set_pl(pl1, pl2);
		if (!ret) {
			cur_pl1 = pl1;
			cur_pl2 = pl2;
		}
	} else {
		ret = -EINVAL;
	}
	mutex_unlock(&lock);
	return ret ? ret : count;
}
static DEVICE_ATTR_RW(cpu_pl);

static struct attribute *omen_power_attrs[] = { &dev_attr_cpu_pl.attr, NULL };
ATTRIBUTE_GROUPS(omen_power);

static int __init omen_power_init(void)
{
	int ret;

	const char *board = dmi_get_system_info(DMI_BOARD_NAME);

	if (!wmi_has_guid(HPWMI_BIOS_GUID))
		return -ENODEV;
	if (!force && (!board || match_string(boards, ARRAY_SIZE(boards), board) < 0)) {
		pr_info("omen_power: board %s not in the supported list (use force=1)\n",
			board ? board : "?");
		return -ENODEV;
	}
	pdev = platform_device_alloc("omen-power", PLATFORM_DEVID_NONE);
	if (!pdev)
		return -ENOMEM;
	pdev->dev.groups = omen_power_groups;
	ret = platform_device_add(pdev);
	if (ret)
		platform_device_put(pdev);
	return ret;
}

static void __exit omen_power_exit(void)
{
	/* Remove the attribute first so no write can race in, then hand
	 * control back to the firmware defaults. */
	platform_device_unregister(pdev);
	mutex_lock(&lock);
	if (cur_pl1 >= 0)
		set_pl(PL_DEFAULT, PL_DEFAULT);
	mutex_unlock(&lock);
}

module_init(omen_power_init);
module_exit(omen_power_exit);
MODULE_DESCRIPTION("HP OMEN CPU power limits via firmware WMI (no thermal limits)");
MODULE_LICENSE("GPL");
