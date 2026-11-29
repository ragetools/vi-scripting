-- F9 turns the noclip on and off. The player is frozen, hidden and unhurt, and put where the keys take it
-- at every tick; the mouse turns the game's camera as usual, and the camera gives the way.
-- Keys by position, QWERTY or AZERTY: W/Z forward, S back, A/Q and D sideways, Space or E up, Ctrl down,
-- Shift faster, Alt slower, Page Up and Page Down change the speed.

local SPEEDS = { 1.0, 2.5, 5.0, 10.0, 20.0, 40.0, 80.0, 160.0 }
local speed = 4
local active = false
local position
local held = {}

local function down(...)
    for _, key in ipairs({ ... }) do
        if IsKeyDown(key) then
            return true
        end
    end
    return false
end

local function axis(plus, minus)
    return (plus and 1 or 0) - (minus and 1 or 0)
end

local function pressed(key)
    local now = IsKeyDown(key)
    local before = held[key]
    held[key] = now
    return now and not before
end

-- The game's camera, in radians: x is the pitch, z the heading.
local function directions()
    local rotation = GetGameplayCamRot(2)
    local pitch, heading = rotation.x, rotation.z
    local forward = vector3(-math.sin(heading) * math.cos(pitch), math.cos(heading) * math.cos(pitch), math.sin(pitch))
    local right = vector3(math.cos(heading), math.sin(heading), 0.0)
    return forward, right
end

local function setNoclip(on)
    local ped = PlayerPedId()
    if on then
        position = GetEntityCoords(ped, false)
    end
    FreezeEntityPosition(ped, on)
    SetEntityCollision(ped, not on, false, false)
    SetEntityInvincible(ped, on)
    SetEntityVisible(ped, not on)
    BlockGameKeyboard(on)
    active = on
    if on then
        Notify(('Noclip on  -  %g m/s  (F9 to land)'):format(SPEEDS[speed]))
    else
        Notify('Noclip off')
    end
end

local function changeSpeed(step)
    speed = math.max(1, math.min(#SPEEDS, speed + step))
    Notify(('Noclip  %g m/s'):format(SPEEDS[speed]), 2)
end

local function fly(seconds)
    if pressed('PAGEUP') or pressed('ADD') then
        changeSpeed(1)
    end
    if pressed('PAGEDOWN') or pressed('SUBTRACT') then
        changeSpeed(-1)
    end
    local ahead = axis(down('W', 'Z'), down('S'))
    local side = axis(down('D'), down('A', 'Q'))
    local lift = axis(down('SPACE', 'E'), down('CTRL'))
    if ahead == 0 and side == 0 and lift == 0 then
        return
    end
    local forward, right = directions()
    local boost = down('SHIFT') and 4.0 or (down('ALT') and 0.25 or 1.0)
    local step = (forward * ahead + right * side + vector3(0.0, 0.0, lift)) * (SPEEDS[speed] * boost * seconds)
    local target = position + step
    -- Refused while the player's update jobs run (it would freeze the game): the next tick tries again.
    if pcall(SetEntityCoords, PlayerPedId(), target, false, false, false, false, -1.0) then
        position = target
    end
end

RegisterCommand('noclip', function()
    setNoclip(not active)
end)

RegisterKeyMapping('noclip', 'Fly through the world', 'keyboard', 'F9')

RegisterCommand('noclipspeed', function(source, args)
    local wanted = tonumber(args[1])
    if wanted then
        for i, value in ipairs(SPEEDS) do
            if value <= wanted then
                speed = i
            end
        end
    end
    print(('Noclip speed %g m/s (speeds: %s)'):format(SPEEDS[speed], table.concat(SPEEDS, ', ')))
end)

exports('isActive', function()
    return active
end)

AddEventHandler('onResourceStop', function(resource)
    if resource == GetCurrentResourceName() and active then
        setNoclip(false)
    end
end)

CreateThread(function()
    local last = GetGameTimer()
    while true do
        Wait(0)
        local now = GetGameTimer()
        if active then
            fly(math.min((now - last) / 1000.0, 0.1))
        end
        last = now
    end
end)
