-- F6 turns the ESP on and off: a box and a name over the player and over the closest vehicle, drawn over the
-- game at every frame by the runtime, with a crosshair in the middle of the screen.

local RANGE = 80.0
local YOU = Draw.Color(90, 220, 120)
local VEHICLE = Draw.Color(255, 190, 60)
local CROSSHAIR = Draw.Color(255, 255, 255, 180)
local LABEL = Draw.TextFlags.Center | Draw.TextFlags.Outline

local active = false

RegisterCommand('esp', function()
    active = not active
    Notify(active and 'ESP on (F6)' or 'ESP off', 2)
end)

RegisterKeyMapping('esp', 'Boxes and names over the player and the closest vehicle', 'keyboard', 'F6')

local function mark(entity, name, color)
    Draw.BoundingBox(entity, color, 1.5)
    Draw.Text3D(GetEntityCoords(entity, false) + vector3(0.0, 0.0, 1.3), name, color)
end

local function crosshair()
    local width, height = Draw.ScreenSize()
    local x, y = width / 2, height / 2
    Draw.Circle(x, y, 6, CROSSHAIR, 1.5)
    Draw.Line(x - 14, y, x - 8, y, CROSSHAIR, 1.5)
    Draw.Line(x + 8, y, x + 14, y, CROSSHAIR, 1.5)
    Draw.Text(x, height - 48, 'ESP', CROSSHAIR, 18, LABEL)
end

CreateThread(function()
    while true do
        Wait(0)
        if active then
            local ped = PlayerPedId()
            local here = GetEntityCoords(ped, false)
            mark(ped, 'you', YOU)
            local riding = GetVehiclePedIsUsing(ped, false)
            local closest = GetClosestVehicle(here, RANGE, 0, 70)
            if not closest:IsNull() and closest ~= riding then
                local distance = #(GetEntityCoords(closest, false) - here)
                mark(closest, ('vehicle  %.0f m'):format(distance), VEHICLE)
            end
            crosshair()
        end
    end
end)
