exports('greet', function(name)
    return ('Hello, %s!'):format(name or 'stranger')
end)

RegisterCommand('pos', function()
    local coords = GetEntityCoords(PlayerPedId(), false)
    print(('^2You are at^7 %.2f, %.2f, %.2f'):format(coords.x, coords.y, coords.z))
end)

RegisterCommand('health', function()
    print(('^2Health^7 %d'):format(GetEntityHealth(PlayerPedId())))
end)

AddEventHandler('onResourceStart', function(resource)
    if resource == GetCurrentResourceName() then
        print('^2hello^7 is running: type ^3pos^7 or ^3health^7 in this console')
    end
end)

CreateThread(function()
    while true do
        Wait(60000)
        TriggerEvent('hello:minute', GetClockHours(), GetClockMinutes())
    end
end)
