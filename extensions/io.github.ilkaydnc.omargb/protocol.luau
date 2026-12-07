--!strict
-- Pure-Luau OpenRGB SDK v0-v4 binary TCP client using Luau's native `buffer`
-- library over `shell.socket.tcp`. Zero Python bridge or OpenRGB-specific Rust code.

local model = require("model")

type ModeInfo = model.ModeInfo
type ZoneInfo = model.ZoneInfo
type SegmentInfo = model.SegmentInfo
type DeviceInfo = model.DeviceInfo

local M = {}

M.MAGIC = "ORGB"
M.HEADER_SIZE = 16
M.DEFAULT_PROTOCOL = 4
M.CLIENT_NAME = "RuneShell"

M.PKT_REQUEST_CONTROLLER_COUNT = 0
M.PKT_REQUEST_CONTROLLER_DATA = 1
M.PKT_REQUEST_PROTOCOL_VERSION = 40
M.PKT_SET_CLIENT_NAME = 50
M.PKT_DEVICE_LIST_UPDATED = 100
M.PKT_REQUEST_PROFILE_LIST = 150
M.PKT_REQUEST_LOAD_PROFILE = 151
M.PKT_REQUEST_SAVE_PROFILE = 152
M.PKT_REQUEST_DELETE_PROFILE = 153
M.PKT_RGBCONTROLLER_RESIZEZONE = 1000
M.PKT_RGBCONTROLLER_UPDATELEDS = 1050
M.PKT_RGBCONTROLLER_UPDATEZONELEDS = 1051
M.PKT_RGBCONTROLLER_UPDATESINGLELED = 1052
M.PKT_RGBCONTROLLER_SETCUSTOMMODE = 1100
M.PKT_RGBCONTROLLER_UPDATEMODE = 1101
M.PKT_RGBCONTROLLER_SAVEMODE = 1102

M.MODE_FLAG_HAS_SPEED = bit32.lshift(1, 0)
M.MODE_FLAG_HAS_DIRECTION_LR = bit32.lshift(1, 1)
M.MODE_FLAG_HAS_DIRECTION_UD = bit32.lshift(1, 2)
M.MODE_FLAG_HAS_DIRECTION_HV = bit32.lshift(1, 3)
M.MODE_FLAG_HAS_BRIGHTNESS = bit32.lshift(1, 4)
M.MODE_FLAG_HAS_PER_LED_COLOR = bit32.lshift(1, 5)
M.MODE_FLAG_HAS_MODE_SPECIFIC_COLOR = bit32.lshift(1, 6)
M.MODE_FLAG_HAS_RANDOM_COLOR = bit32.lshift(1, 7)
M.MODE_FLAG_MANUAL_SAVE = bit32.lshift(1, 8)
M.MODE_FLAG_AUTOMATIC_SAVE = bit32.lshift(1, 9)

M.MODE_COLORS_NONE = 0
M.MODE_COLORS_PER_LED = 1
M.MODE_COLORS_MODE_SPECIFIC = 2
M.MODE_COLORS_RANDOM = 3

M.MAX_PACKET_SIZE = 4 * 1024 * 1024
M.MAX_DEVICES = 256

M.POLL_INTERVAL_MS = 2000
M.POLL_WRITE_HOLDOFF_S = 1.0
M.COLOR_FLUSH_MS = 40

local COLOR_MODE_NAMES: { [number]: string } = {
	[0] = "none",
	[1] = "perLed",
	[2] = "modeSpecific",
	[3] = "random",
}

local ZONE_TYPES: { [number]: string } = {
	[0] = "single",
	[1] = "linear",
	[2] = "matrix",
}

local COLOR_MODE_PREFERENCE: { string } = { "static", "direct", "custom" }

--------------------------------------------------------------------------------
-- Binary Buffer Reader & Writer
--------------------------------------------------------------------------------

type Reader = {
	buf: buffer,
	len: number,
	pos: number,
	u8: (self: Reader) -> number,
	u16: (self: Reader) -> number,
	u32: (self: Reader) -> number,
	i32: (self: Reader) -> number,
	skip: (self: Reader, n: number) -> (),
	str: (self: Reader) -> string,
	color: (self: Reader) -> string,
}

local function newReader(buf: buffer): Reader
	local r: Reader = {
		buf = buf,
		len = buffer.len(buf),
		pos = 0,
		u8 = function(self: Reader): number
			if self.pos + 1 > self.len then
				error("truncated controller data at byte " .. tostring(self.pos))
			end
			local v = buffer.readu8(self.buf, self.pos)
			self.pos += 1
			return v
		end,
		u16 = function(self: Reader): number
			if self.pos + 2 > self.len then
				error("truncated controller data at byte " .. tostring(self.pos))
			end
			local v = buffer.readu16(self.buf, self.pos)
			self.pos += 2
			return v
		end,
		u32 = function(self: Reader): number
			if self.pos + 4 > self.len then
				error("truncated controller data at byte " .. tostring(self.pos))
			end
			local v = buffer.readu32(self.buf, self.pos)
			self.pos += 4
			return v
		end,
		i32 = function(self: Reader): number
			if self.pos + 4 > self.len then
				error("truncated controller data at byte " .. tostring(self.pos))
			end
			local v = buffer.readi32(self.buf, self.pos)
			self.pos += 4
			return v
		end,
		skip = function(self: Reader, n: number)
			if self.pos + n > self.len then
				error("truncated controller data at byte " .. tostring(self.pos))
			end
			self.pos += n
		end,
		str = function(self: Reader): string
			local n = self:u16()
			if self.pos + n > self.len then
				error("truncated string at byte " .. tostring(self.pos))
			end
			if n == 0 then
				return ""
			end
			local raw = buffer.readstring(self.buf, self.pos, n)
			self.pos += n
			local nul = string.find(raw, "\0", 1, true)
			if nul ~= nil then
				return string.sub(raw, 1, nul - 1)
			end
			return raw
		end,
		color = function(self: Reader): string
			-- OpenRGB RGBColor on wire: R, G, B, 0 (little-endian 0x00BBGGRR)
			local cr = self:u8()
			local cg = self:u8()
			local cb = self:u8()
			self:u8()
			return model.rgbToHex(cr, cg, cb)
		end,
	}
	return r
end

type Writer = {
	buf: buffer,
	cap: number,
	len: number,
	ensure: (self: Writer, extra: number) -> (),
	u8: (self: Writer, v: number) -> (),
	u16: (self: Writer, v: number) -> (),
	u32: (self: Writer, v: number) -> (),
	i32: (self: Writer, v: number) -> (),
	str: (self: Writer, s: string) -> (),
	color: (self: Writer, hex: string) -> (),
	finish: (self: Writer) -> buffer,
	finishWithSizePrefix: (self: Writer) -> buffer,
}

local function newWriter(initialCap: number?): Writer
	local cap = initialCap or 64
	local w: Writer = {
		buf = buffer.create(cap),
		cap = cap,
		len = 0,
		ensure = function(self: Writer, extra: number)
			local needed = self.len + extra
			if needed <= self.cap then
				return
			end
			local nextCap = self.cap
			while nextCap < needed do
				nextCap *= 2
			end
			local nextBuf = buffer.create(nextCap)
			if self.len > 0 then
				buffer.copy(nextBuf, 0, self.buf, 0, self.len)
			end
			self.buf = nextBuf
			self.cap = nextCap
		end,
		u8 = function(self: Writer, v: number)
			self:ensure(1)
			buffer.writeu8(self.buf, self.len, v)
			self.len += 1
		end,
		u16 = function(self: Writer, v: number)
			self:ensure(2)
			buffer.writeu16(self.buf, self.len, v)
			self.len += 2
		end,
		u32 = function(self: Writer, v: number)
			self:ensure(4)
			buffer.writeu32(self.buf, self.len, v)
			self.len += 4
		end,
		i32 = function(self: Writer, v: number)
			self:ensure(4)
			buffer.writei32(self.buf, self.len, v)
			self.len += 4
		end,
		str = function(self: Writer, s: string)
			local rawLen = #s + 1
			self:u16(rawLen)
			self:ensure(rawLen)
			if #s > 0 then
				buffer.writestring(self.buf, self.len, s, #s)
			end
			buffer.writeu8(self.buf, self.len + #s, 0)
			self.len += rawLen
		end,
		color = function(self: Writer, hex: string)
			local rgb = model.hexToRgb(hex)
			self:ensure(4)
			buffer.writeu8(self.buf, self.len, rgb.r)
			buffer.writeu8(self.buf, self.len + 1, rgb.g)
			buffer.writeu8(self.buf, self.len + 2, rgb.b)
			buffer.writeu8(self.buf, self.len + 3, 0)
			self.len += 4
		end,
		finish = function(self: Writer): buffer
			local out = buffer.create(self.len)
			if self.len > 0 then
				buffer.copy(out, 0, self.buf, 0, self.len)
			end
			return out
		end,
		finishWithSizePrefix = function(self: Writer): buffer
			local total = self.len + 4
			local out = buffer.create(total)
			buffer.writeu32(out, 0, total)
			if self.len > 0 then
				buffer.copy(out, 4, self.buf, 0, self.len)
			end
			return out
		end,
	}
	return w
end

--------------------------------------------------------------------------------
-- Packet Framing & Payload Encoders / Decoders
--------------------------------------------------------------------------------

function M.encodePacket(devIdx: number, pktId: number, payload: buffer?): buffer
	local payloadLen = if payload ~= nil then buffer.len(payload) else 0
	local pkt = buffer.create(M.HEADER_SIZE + payloadLen)
	buffer.writestring(pkt, 0, M.MAGIC, 4)
	buffer.writeu32(pkt, 4, devIdx)
	buffer.writeu32(pkt, 8, pktId)
	buffer.writeu32(pkt, 12, payloadLen)
	if payload ~= nil and payloadLen > 0 then
		buffer.copy(pkt, M.HEADER_SIZE, payload, 0, payloadLen)
	end
	return pkt
end

function M.decodeHeader(buf: buffer): (boolean, any, number?, number?)
	if buffer.len(buf) < M.HEADER_SIZE then
		return false, "truncated OpenRGB header", nil, nil
	end
	local magic = buffer.readstring(buf, 0, 4)
	if magic ~= M.MAGIC then
		return false, "bad packet magic '" .. magic .. "'", nil, nil
	end
	local devIdx = buffer.readu32(buf, 4)
	local pktId = buffer.readu32(buf, 8)
	local size = buffer.readu32(buf, 12)
	if size > M.MAX_PACKET_SIZE then
		return false,
			"refusing a " .. tostring(size) .. " byte packet (ceiling " .. tostring(M.MAX_PACKET_SIZE) .. ")",
			nil,
			nil
	end
	return true, devIdx, pktId, size
end

function M.encodeU32Payload(v: number): buffer
	local b = buffer.create(4)
	buffer.writeu32(b, 0, v)
	return b
end

function M.encodeCStringPayload(s: string): buffer
	local b = buffer.create(#s + 1)
	if #s > 0 then
		buffer.writestring(b, 0, s, #s)
	end
	buffer.writeu8(b, #s, 0)
	return b
end

function M.encodeModePayload(modeIdx: number, mode: ModeInfo, version: number): buffer
	local w = newWriter(128)
	w:i32(modeIdx)
	w:str(mode.name)
	w:i32(mode.value)
	w:u32(mode.flags)
	w:u32(mode.speedMin)
	w:u32(mode.speedMax)
	if version >= 3 then
		w:u32(mode.brightnessMin)
		w:u32(mode.brightnessMax)
	end
	w:u32(mode.colorsMin)
	w:u32(mode.colorsMax)
	w:u32(mode.speed)
	if version >= 3 then
		w:u32(mode.brightness)
	end
	w:u32(mode.direction)
	w:u32(mode.colorMode)
	w:u16(#mode.colors)
	for _, c in ipairs(mode.colors) do
		w:color(c)
	end
	return w:finishWithSizePrefix()
end

function M.encodeLedsPayload(colors: { string }): buffer
	local w = newWriter(8 + #colors * 4)
	w:u16(#colors)
	for _, c in ipairs(colors) do
		w:color(c)
	end
	return w:finishWithSizePrefix()
end

function M.encodeZoneLedsPayload(zoneIdx: number, colors: { string }): buffer
	local w = newWriter(12 + #colors * 4)
	w:u32(zoneIdx)
	w:u16(#colors)
	for _, c in ipairs(colors) do
		w:color(c)
	end
	return w:finishWithSizePrefix()
end

function M.summarizeColors(dev: DeviceInfo): (string?, boolean, boolean)
	local active = model.activeMode(dev)
	local color: string? = nil
	local uniform = true
	if active ~= nil and active.colorMode == M.MODE_COLORS_PER_LED and #dev._colors > 0 then
		local counts: { [string]: number } = {}
		local bestColor: string? = nil
		local bestCount = 0
		for _, c in ipairs(dev._colors) do
			local nextCount = (counts[c] or 0) + 1
			counts[c] = nextCount
			if nextCount > bestCount then
				bestCount = nextCount
				bestColor = c
			end
		end
		color = bestColor
		uniform = bestCount == #dev._colors
	elseif active ~= nil and active.colorMode == M.MODE_COLORS_MODE_SPECIFIC and #active.colors > 0 then
		color = active.colors[1]
		for i = 2, #active.colors do
			if active.colors[i] ~= color then
				uniform = false
				break
			end
		end
	end
	local supportsColor = active ~= nil and active.acceptsColor
	return color, uniform, supportsColor
end

function M.parseController(payload: buffer, version: number, index: number): DeviceInfo
	local r = newReader(payload)
	local _totalSize = r:u32()
	local devType = r:i32()
	local name = r:str()
	local vendor = if version >= 1 then r:str() else ""
	local description = r:str()
	local fwVersion = r:str()
	local serial = r:str()
	local location = r:str()

	local numModes = r:u16()
	local activeMode = r:i32()
	local modes: { ModeInfo } = {}
	for i = 0, numModes - 1 do
		local mName = r:str()
		local mValue = r:i32()
		local flags = r:u32()
		local speedMin = r:u32()
		local speedMax = r:u32()
		local brightnessMin = 0
		local brightnessMax = 0
		if version >= 3 then
			brightnessMin = r:u32()
			brightnessMax = r:u32()
		end
		local colorsMin = r:u32()
		local colorsMax = r:u32()
		local speed = r:u32()
		local brightness = if version >= 3 then r:u32() else 0
		local direction = r:u32()
		local colorMode = r:u32()
		local nColors = r:u16()
		local modeColors: { string } = {}
		for _ = 1, nColors do
			table.insert(modeColors, r:color())
		end
		local hasDirFlags = bit32.bor(
			M.MODE_FLAG_HAS_DIRECTION_LR,
			M.MODE_FLAG_HAS_DIRECTION_UD,
			M.MODE_FLAG_HAS_DIRECTION_HV
		)
		local modeEntry: ModeInfo = {
			index = i,
			name = mName,
			value = mValue,
			flags = flags,
			speedMin = speedMin,
			speedMax = speedMax,
			brightnessMin = brightnessMin,
			brightnessMax = brightnessMax,
			colorsMin = colorsMin,
			colorsMax = colorsMax,
			speed = speed,
			brightness = brightness,
			direction = direction,
			colorMode = colorMode,
			colorModeName = COLOR_MODE_NAMES[colorMode] or "unknown",
			colors = modeColors,
			hasSpeed = bit32.band(flags, M.MODE_FLAG_HAS_SPEED) ~= 0,
			hasBrightness = bit32.band(flags, M.MODE_FLAG_HAS_BRIGHTNESS) ~= 0
				and version >= 3
				and brightnessMax ~= brightnessMin,
			hasDirection = bit32.band(flags, hasDirFlags) ~= 0,
			acceptsColor = colorMode == M.MODE_COLORS_PER_LED
				or colorMode == M.MODE_COLORS_MODE_SPECIFIC,
			canSave = bit32.band(flags, M.MODE_FLAG_MANUAL_SAVE) ~= 0,
		}
		table.insert(modes, modeEntry)
	end

	local numZones = r:u16()
	local zones: { ZoneInfo } = {}
	for i = 0, numZones - 1 do
		local zName = r:str()
		local zType = r:i32()
		local ledsMin = r:u32()
		local ledsMax = r:u32()
		local ledsCount = r:u32()
		local matrixLen = r:u16()
		if matrixLen > 0 then
			r:skip(matrixLen)
		end
		local segments: { SegmentInfo }? = nil
		if version >= 4 then
			local numSegments = r:u16()
			local segs: { SegmentInfo } = {}
			for _ = 1, numSegments do
				table.insert(segs, {
					name = r:str(),
					type = r:i32(),
					startIdx = r:u32(),
					ledsCount = r:u32(),
				})
			end
			segments = segs
		end
		local zFlags: number? = nil
		if version >= 5 then
			zFlags = r:u32()
		end
		table.insert(zones, {
			index = i,
			name = zName,
			type = zType,
			typeName = ZONE_TYPES[zType] or "unknown",
			ledsMin = ledsMin,
			ledsMax = ledsMax,
			ledsCount = ledsCount,
			segments = segments,
			flags = zFlags,
		})
	end

	local numLeds = r:u16()
	local ledNames: { string } = {}
	for _ = 1, numLeds do
		table.insert(ledNames, r:str())
		local _ledValue = r:u32()
	end

	local numColors = r:u16()
	local colors: { string } = {}
	for _ = 1, numColors do
		table.insert(colors, r:color())
	end

	local dev: DeviceInfo = {
		index = index,
		name = name,
		vendor = vendor,
		type = devType,
		typeName = model.deviceTypeName(devType),
		description = description,
		version = fwVersion,
		serial = serial,
		location = location,
		activeMode = activeMode,
		modes = modes,
		zones = zones,
		ledCount = numLeds,
		ledNames = ledNames,
		color = nil,
		uniform = true,
		supportsColor = false,
		_colors = colors,
	}
	local color, uniform, supportsColor = M.summarizeColors(dev)
	dev.color = color
	dev.uniform = uniform
	dev.supportsColor = supportsColor
	return dev
end

--------------------------------------------------------------------------------
-- TCP SDK Client State Machine
--------------------------------------------------------------------------------

export type Client = {
	host: string,
	port: number,
	clientProtocol: number,
	handle: string?,
	connected: boolean,
	version: number,
	serverVersion: number,
	devices: { DeviceInfo },
	profiles: { string },
	lastError: string,
	dirty: boolean,
	failures: number,
	refusals: number,
	autoStartAttempted: boolean,
	serverStarting: boolean,
	lastWrite: number,
	lastPoll: number,
	lastSnapshot: string,
	rxBuf: buffer?,
	rxPos: number,
	rxLen: number,
	pendingColors: { [number]: string },
}

local function cloneMode(mode: ModeInfo): ModeInfo
	local colorsCopy: { string } = {}
	for i, c in ipairs(mode.colors) do
		colorsCopy[i] = c
	end
	return {
		index = mode.index,
		name = mode.name,
		value = mode.value,
		flags = mode.flags,
		speedMin = mode.speedMin,
		speedMax = mode.speedMax,
		brightnessMin = mode.brightnessMin,
		brightnessMax = mode.brightnessMax,
		colorsMin = mode.colorsMin,
		colorsMax = mode.colorsMax,
		speed = mode.speed,
		brightness = mode.brightness,
		direction = mode.direction,
		colorMode = mode.colorMode,
		colorModeName = mode.colorModeName,
		colors = colorsCopy,
		hasSpeed = mode.hasSpeed,
		hasBrightness = mode.hasBrightness,
		hasDirection = mode.hasDirection,
		acceptsColor = mode.acceptsColor,
		canSave = mode.canSave,
	}
end

local function isRefusedError(errStr: string): boolean
	local lower = string.lower(errStr)
	return string.find(lower, "refused", 1, true) ~= nil
		or string.find(lower, "econnrefused", 1, true) ~= nil
		or string.find(lower, "no openrgb server", 1, true) ~= nil
end

local function isTimeoutError(errStr: string): boolean
	local lower = string.lower(errStr)
	return string.find(lower, "timed out", 1, true) ~= nil
		or string.find(lower, "timeout", 1, true) ~= nil
		or string.find(lower, "wouldblock", 1, true) ~= nil
end

local function snapshotDevices(devices: { DeviceInfo }): string
	local parts: { string } = {}
	for _, dev in ipairs(devices) do
		local m = model.activeMode(dev)
		local speed = if m ~= nil then m.speed else 0
		local brightness = if m ~= nil then m.brightness else 0
		table.insert(
			parts,
			table.concat({
				tostring(dev.index),
				dev.name,
				tostring(dev.activeMode),
				dev.color or "",
				tostring(speed),
				tostring(brightness),
				tostring(dev.ledCount),
			}, "|")
		)
	end
	return table.concat(parts, ";")
end

function M.newClient(host: string?, port: number?): Client
	return {
		host = host or "127.0.0.1",
		port = port or 6742,
		clientProtocol = M.DEFAULT_PROTOCOL,
		handle = nil,
		connected = false,
		version = 0,
		serverVersion = 0,
		devices = {},
		profiles = {},
		lastError = "",
		dirty = false,
		failures = 0,
		refusals = 0,
		autoStartAttempted = false,
		serverStarting = false,
		lastWrite = 0,
		lastPoll = 0,
		lastSnapshot = "",
		rxBuf = nil,
		rxPos = 0,
		rxLen = 0,
		pendingColors = {},
	}
end

function M.close(client: Client)
	if client.handle ~= nil then
		local h = client.handle
		client.handle = nil
		pcall(function()
			shell.socket.tcp.close(h)
		end)
	end
	client.connected = false
	client.dirty = false
	client.rxBuf = nil
	client.rxPos = 0
	client.rxLen = 0
end

local function rxAppend(client: Client, chunk: buffer)
	local chunkLen = buffer.len(chunk)
	if chunkLen == 0 then
		return
	end
	local avail = client.rxLen - client.rxPos
	if avail <= 0 or client.rxBuf == nil then
		client.rxBuf = chunk
		client.rxPos = 0
		client.rxLen = chunkLen
		return
	end
	local combined = buffer.create(avail + chunkLen)
	buffer.copy(combined, 0, client.rxBuf, client.rxPos, avail)
	buffer.copy(combined, avail, chunk, 0, chunkLen)
	client.rxBuf = combined
	client.rxPos = 0
	client.rxLen = avail + chunkLen
end

local function recvExact(client: Client, n: number, timeoutMs: number?): (boolean, any)
	if n == 0 then
		return true, buffer.create(0)
	end
	local h = client.handle
	if h == nil then
		return false, "not connected"
	end
	local timeout = timeoutMs or 3000
	while (client.rxLen - client.rxPos) < n do
		local want = n - (client.rxLen - client.rxPos)
		local ok, chunk = pcall(shell.socket.tcp.recv_bytes, h, want, timeout)
		if not ok then
			return false, tostring(chunk)
		end
		if chunk == nil or buffer.len(chunk) == 0 then
			return false, "the OpenRGB server closed the connection"
		end
		rxAppend(client, chunk)
	end
	local out = buffer.create(n)
	local rxBuf = client.rxBuf :: buffer
	buffer.copy(out, 0, rxBuf, client.rxPos, n)
	client.rxPos += n
	if client.rxPos >= client.rxLen then
		client.rxBuf = nil
		client.rxPos = 0
		client.rxLen = 0
	end
	return true, out
end

function M.sendPacket(client: Client, devIdx: number, pktId: number, payload: buffer?): (boolean, string?)
	local h = client.handle
	if h == nil then
		return false, "not connected"
	end
	if
		pktId >= M.PKT_RGBCONTROLLER_RESIZEZONE
		or pktId == M.PKT_REQUEST_LOAD_PROFILE
		or pktId == M.PKT_REQUEST_SAVE_PROFILE
	then
		client.lastWrite = os.clock()
	end
	local pkt = M.encodePacket(devIdx, pktId, payload)
	local ok, err = pcall(shell.socket.tcp.send_bytes, h, pkt)
	if not ok then
		return false, tostring(err)
	end
	return true, nil
end

function M.recvPacket(client: Client, timeoutMs: number?): (boolean, any, number?, buffer?)
	local okHdr, hdrOrErr = recvExact(client, M.HEADER_SIZE, timeoutMs)
	if not okHdr then
		return false, hdrOrErr, nil, nil
	end
	local okDec, devIdxOrErr, pktId, size = M.decodeHeader(hdrOrErr :: buffer)
	if not okDec then
		return false, devIdxOrErr, nil, nil
	end
	local payloadSize = size :: number
	local payload: buffer
	if payloadSize > 0 then
		local okBody, bodyOrErr = recvExact(client, payloadSize, timeoutMs)
		if not okBody then
			return false, bodyOrErr, nil, nil
		end
		payload = bodyOrErr :: buffer
	else
		payload = buffer.create(0)
	end
	return true, devIdxOrErr, pktId, payload
end

local function handleUnsolicited(client: Client, _devIdx: number, pktId: number, _payload: buffer)
	if pktId == M.PKT_DEVICE_LIST_UPDATED then
		client.dirty = true
	end
end

function M.request(
	client: Client,
	devIdx: number,
	pktId: number,
	payload: buffer?,
	expect: number?,
	timeoutMs: number?
): (boolean, any)
	local okSend, sendErr = M.sendPacket(client, devIdx, pktId, payload)
	if not okSend then
		return false, sendErr
	end
	if expect == nil then
		return true, nil
	end
	local guardLimit = 64
	for _ = 1, guardLimit do
		local okRecv, rDevIdx, rPktId, rPayload = M.recvPacket(client, timeoutMs or 5000)
		if not okRecv then
			return false, rDevIdx
		end
		if rPktId == expect and (expect ~= M.PKT_REQUEST_CONTROLLER_DATA or rDevIdx == devIdx) then
			return true, rPayload
		end
		handleUnsolicited(client, rDevIdx :: number, rPktId :: number, rPayload :: buffer)
	end
	return false, "exceeded unsolicited packet limit waiting for packet " .. tostring(expect)
end

local function handshake(client: Client): (boolean, string?)
	local reqPayload = M.encodeU32Payload(client.clientProtocol)
	local okVer, verData = M.request(
		client,
		0,
		M.PKT_REQUEST_PROTOCOL_VERSION,
		reqPayload,
		M.PKT_REQUEST_PROTOCOL_VERSION,
		2000
	)
	if okVer and verData ~= nil and buffer.len(verData) >= 4 then
		client.serverVersion = buffer.readu32(verData, 0)
	elseif not okVer and isTimeoutError(tostring(verData)) then
		-- Legacy OpenRGB v0 servers ignore PKT_REQUEST_PROTOCOL_VERSION.
		client.serverVersion = 0
	elseif not okVer then
		return false, tostring(verData)
	else
		client.serverVersion = 0
	end
	client.version = math.min(client.clientProtocol, client.serverVersion)
	local okName, nameErr = M.sendPacket(client, 0, M.PKT_SET_CLIENT_NAME, M.encodeCStringPayload(M.CLIENT_NAME))
	if not okName then
		return false, nameErr
	end
	return true, nil
end

function M.fetchDeviceCount(client: Client): (boolean, any)
	local ok, data = M.request(client, 0, M.PKT_REQUEST_CONTROLLER_COUNT, nil, M.PKT_REQUEST_CONTROLLER_COUNT, 5000)
	if not ok then
		return false, data
	end
	if data == nil or buffer.len(data) < 4 then
		return false, "truncated controller count"
	end
	local count = buffer.readu32(data, 0)
	if count > M.MAX_DEVICES then
		return false, "refusing to enumerate " .. tostring(count) .. " devices"
	end
	return true, count
end

function M.fetchDevice(client: Client, index: number): (boolean, any)
	local payload: buffer? = if client.version >= 1 then M.encodeU32Payload(client.version) else nil
	local ok, data = M.request(client, index, M.PKT_REQUEST_CONTROLLER_DATA, payload, M.PKT_REQUEST_CONTROLLER_DATA, 5000)
	if not ok then
		return false, data
	end
	local parseOk, devOrErr = pcall(M.parseController, data :: buffer, client.version, index)
	if not parseOk then
		return false, tostring(devOrErr)
	end
	return true, devOrErr
end

function M.refreshAll(client: Client): (boolean, string?)
	local okCount, countOrErr = M.fetchDeviceCount(client)
	if not okCount then
		return false, tostring(countOrErr)
	end
	local count = countOrErr :: number
	local devices: { DeviceInfo } = {}
	for i = 0, count - 1 do
		local okDev, devOrErr = M.fetchDevice(client, i)
		if not okDev then
			return false, tostring(devOrErr)
		end
		table.insert(devices, devOrErr :: DeviceInfo)
	end
	client.devices = devices
	client.dirty = false
	client.failures = 0
	client.refusals = 0
	client.lastError = ""
	client.lastPoll = os.clock()
	client.lastSnapshot = snapshotDevices(devices)
	return true, nil
end

function M.refreshDevice(client: Client, devIdx: number): (boolean, string?)
	if devIdx < 0 or devIdx >= #client.devices then
		return false, "invalid device index " .. tostring(devIdx)
	end
	local okDev, devOrErr = M.fetchDevice(client, devIdx)
	if not okDev then
		return false, tostring(devOrErr)
	end
	client.devices[devIdx + 1] = devOrErr :: DeviceInfo
	client.lastSnapshot = snapshotDevices(client.devices)
	return true, nil
end

function M.drop(client: Client, reason: string)
	M.close(client)
	client.devices = {}
	client.lastError = reason
	client.failures += 1
	if isRefusedError(reason) then
		client.refusals += 1
	end
end

function M.startServer(client: Client): (boolean, string?)
	client.autoStartAttempted = true
	client.serverStarting = true
	local ok, pidOrErr = pcall(shell.process.spawn_detached, "openrgb", {
		"--server",
		"--server-port",
		tostring(client.port),
		"--noautoconnect",
	})
	if not ok then
		client.serverStarting = false
		return false, tostring(pidOrErr)
	end
	return true, nil
end

function M.connect(client: Client, autoStartServer: boolean?): (boolean, string?)
	M.close(client)
	local okConn, handleOrErr = pcall(shell.socket.tcp.connect, client.host, client.port, { nodelay = true })
	if not okConn then
		local reason = tostring(handleOrErr)
		M.drop(client, reason)
		if autoStartServer == true and not client.autoStartAttempted and client.refusals >= 2 then
			M.startServer(client)
		end
		return false, reason
	end
	client.handle = handleOrErr :: string
	client.connected = true

	local okHs, hsErr = handshake(client)
	if not okHs then
		local reason = hsErr or "OpenRGB handshake failed"
		M.drop(client, reason)
		return false, reason
	end

	local okRef, refErr = M.refreshAll(client)
	if not okRef then
		local reason = refErr or "OpenRGB refresh failed"
		M.drop(client, reason)
		return false, reason
	end

	client.serverStarting = false
	return true, nil
end

-- Diff-polls the OpenRGB server while respecting the 1.0s post-write holdoff.
-- Returns (changed, err).
function M.pollDevices(client: Client, nowSec: number?): (boolean, string?)
	if not client.connected then
		return false, "not connected"
	end
	local now = nowSec or os.clock()
	if not client.dirty and (now - client.lastWrite) < M.POLL_WRITE_HOLDOFF_S then
		return false, nil
	end
	client.lastPoll = now
	local prevSnap = client.lastSnapshot
	local okRef, refErr = M.refreshAll(client)
	if not okRef then
		M.drop(client, refErr or "poll failed")
		return true, refErr
	end
	return client.lastSnapshot ~= prevSnap, nil
end

--------------------------------------------------------------------------------
-- Device Write Commands
--------------------------------------------------------------------------------

local function getDevice(client: Client, devIdx: number): DeviceInfo?
	if devIdx < 0 or devIdx >= #client.devices then
		return nil
	end
	return client.devices[devIdx + 1]
end

local function pickColorMode(dev: DeviceInfo): ModeInfo?
	local active = model.activeMode(dev)
	if active ~= nil and active.acceptsColor then
		return active
	end
	local byName: { [string]: ModeInfo } = {}
	for _, m in ipairs(dev.modes) do
		if m.acceptsColor then
			local key = string.lower(string.match(m.name, "^%s*(.-)%s*$") or "")
			if byName[key] == nil then
				byName[key] = m
			end
		end
	end
	for _, preferred in ipairs(COLOR_MODE_PREFERENCE) do
		if byName[preferred] ~= nil then
			return byName[preferred]
		end
	end
	for _, m in ipairs(dev.modes) do
		if m.acceptsColor then
			return m
		end
	end
	return nil
end

local function repeatColor(hex: string, count: number): { string }
	local out: { string } = {}
	for i = 1, count do
		out[i] = hex
	end
	return out
end

function M.sendMode(client: Client, dev: DeviceInfo, mode: ModeInfo, save: boolean?): (boolean, string?)
	local pktId = if save == true then M.PKT_RGBCONTROLLER_SAVEMODE else M.PKT_RGBCONTROLLER_UPDATEMODE
	local payload = M.encodeModePayload(mode.index, mode, client.version)
	return M.sendPacket(client, dev.index, pktId, payload)
end

function M.applyMode(client: Client, dev: DeviceInfo, mode: ModeInfo, color: string?): (boolean, string?)
	local updated = cloneMode(mode)
	local resolvedColor = if color ~= nil then model.hexOf(color) else ""
	if updated.colorMode == M.MODE_COLORS_MODE_SPECIFIC then
		if resolvedColor == "" and #updated.colors == 0 then
			resolvedColor = model.hexOf(dev.color)
			if resolvedColor == "" then
				resolvedColor = "#ffffff"
			end
		end
		if resolvedColor ~= "" then
			local maxC = if updated.colorsMax > 0 then updated.colorsMax else 1
			local want = math.max(updated.colorsMin, math.min(math.max(#updated.colors, 1), maxC))
			updated.colors = repeatColor(resolvedColor, want)
		end
	end

	local okMode, modeErr = M.sendMode(client, dev, updated, false)
	if not okMode then
		return false, modeErr
	end

	dev.activeMode = updated.index
	dev.modes[updated.index + 1] = updated

	if updated.colorMode == M.MODE_COLORS_PER_LED and resolvedColor ~= "" and dev.ledCount > 0 then
		local ledColors = repeatColor(resolvedColor, dev.ledCount)
		local okLeds, ledsErr =
			M.sendPacket(client, dev.index, M.PKT_RGBCONTROLLER_UPDATELEDS, M.encodeLedsPayload(ledColors))
		if not okLeds then
			return false, ledsErr
		end
		dev._colors = ledColors
	end

	local c, uniform, supports = M.summarizeColors(dev)
	dev.color = c
	dev.uniform = uniform
	dev.supportsColor = supports
	return true, nil
end

function M.setColor(client: Client, devIdx: number, hex: string, zoneIdx: number?, quiet: boolean?): (boolean, string?)
	local dev = getDevice(client, devIdx)
	if dev == nil then
		return false, "no device " .. tostring(devIdx)
	end
	local color = model.hexOf(hex)
	if color == "" then
		return false, "invalid color"
	end
	if quiet ~= true then
		client.pendingColors[devIdx] = nil
	end
	local active = model.activeMode(dev)
	if active == nil or not active.acceptsColor then
		local target = pickColorMode(dev)
		if target == nil then
			return false, dev.name .. " has no mode that takes a color"
		end
		return M.applyMode(client, dev, target, color)
	end
	if active.colorMode == M.MODE_COLORS_PER_LED then
		if zoneIdx == nil then
			if dev.ledCount <= 0 then
				return false, dev.name .. " has no LEDs"
			end
			local ledColors = repeatColor(color, dev.ledCount)
			local ok, err = M.sendPacket(client, dev.index, M.PKT_RGBCONTROLLER_UPDATELEDS, M.encodeLedsPayload(ledColors))
			if not ok then
				return false, err
			end
			dev._colors = ledColors
			dev.color = color
			dev.uniform = true
			return true, nil
		else
			local zone = dev.zones[zoneIdx + 1]
			if zone == nil then
				return false, "no zone " .. tostring(zoneIdx) .. " on " .. dev.name
			end
			local ledColors = repeatColor(color, zone.ledsCount)
			local ok, err = M.sendPacket(
				client,
				dev.index,
				M.PKT_RGBCONTROLLER_UPDATEZONELEDS,
				M.encodeZoneLedsPayload(zoneIdx, ledColors)
			)
			if not ok then
				return false, err
			end
			return true, nil
		end
	else
		return M.applyMode(client, dev, active, color)
	end
end

function M.setMode(client: Client, devIdx: number, modeIdx: number, color: string?): (boolean, string?)
	local dev = getDevice(client, devIdx)
	if dev == nil then
		return false, "no device " .. tostring(devIdx)
	end
	local mode = dev.modes[modeIdx + 1]
	if mode == nil then
		return false, "no mode " .. tostring(modeIdx) .. " on " .. dev.name
	end
	return M.applyMode(client, dev, mode, color)
end

function M.setBrightness(client: Client, devIdx: number, rawValue: number): (boolean, string?)
	local dev = getDevice(client, devIdx)
	if dev == nil then
		return false, "no device " .. tostring(devIdx)
	end
	local active = model.activeMode(dev)
	if active == nil or not active.hasBrightness then
		return false, dev.name .. " has no brightness control"
	end
	local lo = math.min(active.brightnessMin, active.brightnessMax)
	local hi = math.max(active.brightnessMin, active.brightnessMax)
	local val = model.clamp(model.round(rawValue), lo, hi)
	local updated = cloneMode(active)
	updated.brightness = val
	local ok, err = M.sendMode(client, dev, updated, false)
	if not ok then
		return false, err
	end
	dev.modes[updated.index + 1] = updated
	return true, nil
end

function M.setSpeed(client: Client, devIdx: number, rawValue: number): (boolean, string?)
	local dev = getDevice(client, devIdx)
	if dev == nil then
		return false, "no device " .. tostring(devIdx)
	end
	local active = model.activeMode(dev)
	if active == nil or not active.hasSpeed then
		return false, dev.name .. " has no speed control"
	end
	local lo = math.min(active.speedMin, active.speedMax)
	local hi = math.max(active.speedMin, active.speedMax)
	local val = model.clamp(model.round(rawValue), lo, hi)
	local updated = cloneMode(active)
	updated.speed = val
	local ok, err = M.sendMode(client, dev, updated, false)
	if not ok then
		return false, err
	end
	dev.modes[updated.index + 1] = updated
	return true, nil
end

function M.saveDevice(client: Client, devIdx: number): (boolean, string?)
	local dev = getDevice(client, devIdx)
	if dev == nil then
		return false, "no device " .. tostring(devIdx)
	end
	local active = model.activeMode(dev)
	if active == nil or not active.canSave then
		return false, dev.name .. " cannot save current mode"
	end
	return M.sendMode(client, dev, active, true)
end

function M.setAll(client: Client, hex: string, skipNames: { [string]: any }?): (boolean, string?)
	local color = model.hexOf(hex)
	if color == "" then
		return false, "invalid color"
	end
	local hadSuccess = false
	local lastErr: string? = nil
	for _, dev in ipairs(client.devices) do
		if skipNames ~= nil and skipNames[dev.name] ~= nil then
			continue
		end
		local ok, err = M.setColor(client, dev.index, color, nil, false)
		if ok then
			hadSuccess = true
		else
			lastErr = err
		end
	end
	if not hadSuccess and lastErr ~= nil then
		return false, lastErr
	end
	return true, nil
end

function M.queuePreviewColor(client: Client, devIdx: number, hex: string): boolean
	local color = model.hexOf(hex)
	if color == "" or getDevice(client, devIdx) == nil then
		return false
	end
	client.pendingColors[devIdx] = color
	return true
end

function M.flushPendingColors(client: Client): number
	local sent = 0
	local batch = client.pendingColors
	client.pendingColors = {}
	for devIdx, color in pairs(batch) do
		local ok = M.setColor(client, devIdx, color, nil, true)
		if ok then
			sent += 1
		end
	end
	return sent
end

return M
