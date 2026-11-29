RegisterCommand('time', function(source, args)
    local hour = tonumber(args[1])
    if not hour then
        print(('It is %02d:%02d'):format(GetClockHours(), GetClockMinutes()))
        return
    end
    local minute = tonumber(args[2]) or 0
    SetClockTime(hour, minute, 0, false)
    print(('Clock set to %02d:%02d. %s'):format(hour, minute, exports.hello:greet('time traveller')))
end)

AddEventHandler('hello:minute', function(hour, minute)
    if hour == 0 and minute == 0 then
        print('^5It is midnight.^7')
    end
end)
