import { describe, expect, it } from "vitest";
import type { Device, DeviceGroup, DeviceInput } from "../../services/api";
import { bucketOf, countDevices, descendantIds, filterDevices, formatSkew, groupPath, hostKey, paginate, validateDevice, validHost, type Query } from "./model";

function dev(over: Partial<Device>): Device {
  return {
    id: 1,
    name: "Recorder",
    kind: "nvr",
    driver: "dahua",
    manufacturer: "Dahua",
    model: "NVR",
    firmware: "",
    serial_number: "",
    host: "192.0.2.1",
    http_port: 80,
    rtsp_port: 554,
    use_https: false,
    username: "admin",
    has_password: true,
    rtsp_transport: "tcp",
    group_id: null,
    enabled: true,
    status: "online",
    status_detail: "",
    last_seen_at: null,
    notes: "",
    channel_count: 16,
    created_at: "",
    updated_at: "",
    ...over,
  };
}

const groups: DeviceGroup[] = [
  { id: 1, parent_id: null, name: "Academic Block", kind: "building", sort_order: 0 },
  { id: 2, parent_id: 1, name: "Library", kind: "floor", sort_order: 0 },
  { id: 3, parent_id: null, name: "Hostels", kind: "building", sort_order: 0 },
];

const q = (over: Partial<Query> = {}): Query => ({ text: "", bucket: "all", kind: "", groupIds: null, sort: { key: "host", dir: "asc" }, ...over });

describe("status buckets and counts", () => {
  it("puts rejected logins and errors under Offline, and disabled devices apart", () => {
    expect(bucketOf({ enabled: true, status: "auth_failed" })).toBe("offline");
    expect(bucketOf({ enabled: true, status: "error" })).toBe("offline");
    expect(bucketOf({ enabled: true, status: "unknown" })).toBe("unknown");
    expect(bucketOf({ enabled: false, status: "online" })).toBe("disabled");
  });
  it("counts add up to the total", () => {
    const c = countDevices([dev({}), dev({ status: "offline" }), dev({ status: "auth_failed" }), dev({ status: "unknown" }), dev({ enabled: false })]);
    expect(c).toEqual({ all: 5, online: 1, offline: 2, unknown: 1, disabled: 1 });
    expect(c.online + c.offline + c.unknown + c.disabled).toBe(c.all);
  });
});

describe("sorting and filtering", () => {
  const list = [
    dev({ id: 1, name: "B", host: "192.0.2.100", status: "offline", group_id: 2 }),
    dev({ id: 2, name: "A", host: "192.0.2.32", kind: "dvr", serial_number: "8L00000PAZ0163A" }),
    dev({ id: 3, name: "C", host: "192.0.2.9", group_id: 3 }),
  ];
  it("sorts IP addresses numerically", () => {
    expect(filterDevices(list, groups, q()).map((d) => d.host)).toEqual(["192.0.2.9", "192.0.2.32", "192.0.2.100"]);
    expect(hostKey("10.0.0.2") < hostKey("10.0.0.10")).toBe(true);
  });
  it("sorts descending and by name", () => {
    expect(filterDevices(list, groups, q({ sort: { key: "name", dir: "desc" } })).map((d) => d.name)).toEqual(["C", "B", "A"]);
  });
  it("searches name, IP, serial and location", () => {
    expect(filterDevices(list, groups, q({ text: "163a" })).map((d) => d.id)).toEqual([2]);
    expect(filterDevices(list, groups, q({ text: "library" })).map((d) => d.id)).toEqual([1]);
    expect(filterDevices(list, groups, q({ text: "0.2.9" })).map((d) => d.id)).toEqual([3]);
  });
  it("filters by status, type and location including sub-places", () => {
    expect(filterDevices(list, groups, q({ bucket: "offline" })).map((d) => d.id)).toEqual([1]);
    expect(filterDevices(list, groups, q({ kind: "dvr" })).map((d) => d.id)).toEqual([2]);
    expect(filterDevices(list, groups, q({ groupIds: descendantIds(groups, 1) })).map((d) => d.id)).toEqual([1]);
    expect(filterDevices(list, groups, q({ groupIds: new Set() })).map((d) => d.id)).toEqual([2]);
  });
  it("names places with their parents", () => {
    expect(groupPath(groups, 2)).toBe("Academic Block › Library");
    expect(groupPath(groups, null)).toBe("");
  });
});

describe("pagination", () => {
  it("clamps the page and slices rows", () => {
    const items = Array.from({ length: 26 }, (_, i) => i + 1);
    expect(paginate(items, 3, 12)).toEqual({ rows: [25, 26], page: 3, pages: 3 });
    expect(paginate(items, 9, 12).page).toBe(3);
    expect(paginate([], 1, 12)).toEqual({ rows: [], page: 1, pages: 1 });
  });
});

describe("validation", () => {
  const form = (over: Partial<DeviceInput> = {}): DeviceInput => ({
    name: "Library NVR",
    kind: "nvr",
    driver: "dahua",
    host: "192.0.2.52",
    http_port: 80,
    rtsp_port: 554,
    use_https: false,
    username: "admin",
    password: "secret",
    rtsp_transport: "tcp",
    group_id: null,
    enabled: true,
    notes: "",
    manufacturer: "",
    model: "",
    ...over,
  });
  it("accepts a complete device", () => {
    expect(validateDevice(form(), { isNew: true, passwordTouched: true })).toEqual({});
  });
  it("rejects incomplete addresses, bad ports and missing name or password", () => {
    const e = validateDevice(form({ name: " ", host: "192.0.2.", http_port: 0, rtsp_port: 70000, password: "" }), { isNew: true, passwordTouched: true });
    expect(Object.keys(e).sort()).toEqual(["host", "http_port", "name", "password", "rtsp_port"]);
  });
  it("keeps the stored password when editing without touching it", () => {
    expect(validateDevice(form({ password: null }), { isNew: false, passwordTouched: false })).toEqual({});
  });
  it("recognises IPv4, host names and IPv6", () => {
    expect(validHost("192.0.2.244")).toBe(true);
    expect(validHost("256.1.1.1")).toBe(false);
    expect(validHost("nvr-01.site.local")).toBe(true);
    expect(validHost("fe80::1")).toBe(true);
    expect(validHost("bad host")).toBe(false);
  });
});

describe("clock offset", () => {
  it("formats and warns at 30 s", () => {
    expect(formatSkew(null)).toBeNull();
    expect(formatSkew(12)).toEqual({ text: "+12 s", warn: false });
    expect(formatSkew(-45)).toEqual({ text: "−45 s", warn: true });
    expect(formatSkew(7200)?.text).toBe("+2.0 h");
  });
});
