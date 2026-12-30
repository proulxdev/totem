--!strict
-- Run in Roblox Studio (e.g., via Studio MCP `execute_luau`) on an empty/test place
-- to dump ground-truth `Model:PivotTo()` `BasePart.CFrame` values for `tests/fixtures/studio_oracle.json`.

local HttpService = game:GetService("HttpService")

type SerializedCFrame = {
	position: { number },
	orientation: { { number } },
}

type OracleCase = {
	name: string,
	target_pivot: SerializedCFrame,
	resolved_pivot: SerializedCFrame,
	parts: { [string]: SerializedCFrame },
}

local function serializeCFrame(cf: CFrame): SerializedCFrame
	local x, y, z, r00, r01, r02, r10, r11, r12, r20, r21, r22 = cf:GetComponents()
	return {
		position = { x, y, z },
		orientation = {
			{ r00, r01, r02 },
			{ r10, r11, r12 },
			{ r20, r21, r22 },
		},
	}
end

local tempRoot = Instance.new("Folder")
tempRoot.Name = "_TotemOracleScratch"
tempRoot.Parent = workspace

local cases: { OracleCase } = {}

-- Case 1: PrimaryPart with non-zero PivotOffset + child Part
do
	local model = Instance.new("Model")
	model.Name = "OraclePrimaryOffset"

	local primary = Instance.new("Part")
	primary.Name = "Base"
	primary.Size = Vector3.new(4, 2, 2)
	primary.CFrame = CFrame.new(1, 2, 3) * CFrame.fromOrientation(math.rad(10), math.rad(25), math.rad(-5))
	primary.PivotOffset = CFrame.new(0, -1, 0.5) * CFrame.fromOrientation(0, math.rad(15), 0)
	primary.Parent = model

	local detail = Instance.new("Part")
	detail.Name = "Turret"
	detail.Size = Vector3.new(1, 1, 3)
	detail.CFrame = CFrame.new(2.5, 3.5, 1.5) * CFrame.fromOrientation(math.rad(-20), math.rad(40), math.rad(15))
	detail.Parent = model

	model.PrimaryPart = primary
	model.Parent = tempRoot

	local targetPivot = CFrame.new(25, 10, -15) * CFrame.fromOrientation(math.rad(20), math.rad(45), math.rad(-10))
	model:PivotTo(targetPivot)

	table.insert(cases, {
		name = "primary_part_with_pivot_offset",
		target_pivot = serializeCFrame(targetPivot),
		resolved_pivot = serializeCFrame(model:GetPivot()),
		parts = {
			Base = serializeCFrame(primary.CFrame),
			Turret = serializeCFrame(detail.CFrame),
		},
	})
end

-- Case 2: WorldPivot without PrimaryPart
do
	local model = Instance.new("Model")
	model.Name = "OracleWorldPivot"
	model.WorldPivot = CFrame.new(0, 1, 0) * CFrame.fromOrientation(0, math.rad(30), 0)

	local body = Instance.new("Part")
	body.Name = "Body"
	body.Size = Vector3.new(3, 2, 1)
	body.CFrame = CFrame.new(1.5, 2, -0.5) * CFrame.fromOrientation(math.rad(5), math.rad(60), math.rad(10))
	body.Parent = model

	model.Parent = tempRoot

	local targetPivot = CFrame.new(-12, 4, 8) * CFrame.fromOrientation(math.rad(-15), math.rad(90), math.rad(25))
	model:PivotTo(targetPivot)

	table.insert(cases, {
		name = "world_pivot_without_primary_part",
		target_pivot = serializeCFrame(targetPivot),
		resolved_pivot = serializeCFrame(model:GetPivot()),
		parts = {
			Body = serializeCFrame(body.CFrame),
		},
	})
end

local payload = HttpService:JSONEncode({
	schema_version = 1,
	cases = cases,
})

tempRoot:Destroy()
print(payload)
return payload
