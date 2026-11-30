-- F7 opens a window that sets the clock; a small clock stays in the corner of the screen. Like the game's own
-- drawing, a window shows only for the ticks it is drawn in: the thread below draws it at every tick.

local open = false
local showClock = true
local hour, minute = 12, 0

local PRESETS = {
    { 'Dawn', 6 },
    { 'Noon', 12 },
    { 'Dusk', 19 },
    { 'Night', 0 },
}

local CLOCK_FLAGS = ImGui.WindowFlags.NoDecoration
    | ImGui.WindowFlags.AlwaysAutoResize
    | ImGui.WindowFlags.NoSavedSettings
    | ImGui.WindowFlags.NoFocusOnAppearing
    | ImGui.WindowFlags.NoNav
    | ImGui.WindowFlags.NoInputs

local function setOpen(on)
    open = on
    -- While the window is open, the mouse and the keyboard are the window's and not the game's.
    ImGui.SetInteractive(on)
    if on then
        hour, minute = GetClockHours(), GetClockMinutes()
    end
end

RegisterCommand('imgui', function()
    setOpen(not open)
end)

RegisterKeyMapping('imgui', 'Open the ImGui example window', 'keyboard', 'F7')

local function setClock(h, m)
    hour, minute = h, m
    SetClockTime(hour, minute, 0, false)
end

local function window()
    ImGui.SetNextWindowPos(80, 120, ImGui.Cond.FirstUseEver)
    ImGui.SetNextWindowSize(380, 0, ImGui.Cond.FirstUseEver)
    local visible, stillOpen = ImGui.Begin('Time of day', true)
    if visible then
        ImGui.Text(('In game it is %02d:%02d'):format(GetClockHours(), GetClockMinutes()))
        ImGui.ProgressBar(minute / 60, -1, 0, ('%d min'):format(minute))
        ImGui.Separator()
        local hourChanged, minuteChanged
        hour, hourChanged = ImGui.SliderInt('Hour', hour, 0, 23)
        minute, minuteChanged = ImGui.SliderInt('Minute', minute, 0, 59, '%02d')
        if hourChanged or minuteChanged then
            setClock(hour, minute)
        end
        for i, preset in ipairs(PRESETS) do
            if i > 1 then
                ImGui.SameLine()
            end
            if ImGui.Button(preset[1], 80, 0) then
                setClock(preset[2], 0)
            end
        end
        showClock = ImGui.Checkbox('Clock in the corner', showClock)
        ImGui.TextDisabled('F7 closes this window')
    end
    ImGui.End()
    if not stillOpen then
        setOpen(false)
    end
end

local function clock()
    local width = ImGui.GetDisplaySize()
    ImGui.SetNextWindowPos(width - 16, 16, ImGui.Cond.Always, 1, 0)
    ImGui.SetNextWindowBgAlpha(0.35)
    ImGui.Begin('Clock', nil, CLOCK_FLAGS)
    ImGui.Text(('%02d:%02d'):format(GetClockHours(), GetClockMinutes()))
    ImGui.End()
end

CreateThread(function()
    while true do
        if showClock then
            clock()
        end
        if open then
            window()
        end
        Wait(0)
    end
end)
