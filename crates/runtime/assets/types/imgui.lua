---@meta
-- The ImGui and Draw API of vi-scripting, written by the runtime at each start. Do not edit: it is rewritten.

---0xAARRGGBB (0xFFFF0000 is opaque red), or an {r, g, b, a} table of 0-255 where a defaults to 255.
---@alias Color integer|integer[]

---@alias Point vector3|{x: number, y: number, z: number}|number[]

ImGui = {}

---@param name string
---@param open? boolean nil: no close button
---@param flags? integer ImGui.WindowFlags
---@return boolean visible
---@return boolean open
function ImGui.Begin(name, open, flags) end

function ImGui.End() end

---@param id string
---@param w? number
---@param h? number
---@param border? boolean
---@param flags? integer ImGui.WindowFlags
---@return boolean visible
function ImGui.BeginChild(id, w, h, border, flags) end

function ImGui.EndChild() end

---@param x number
---@param y number
---@param cond? integer ImGui.Cond
---@param pivotX? number
---@param pivotY? number
function ImGui.SetNextWindowPos(x, y, cond, pivotX, pivotY) end

---@param w number
---@param h number
---@param cond? integer ImGui.Cond
function ImGui.SetNextWindowSize(w, h, cond) end

---@param alpha number
function ImGui.SetNextWindowBgAlpha(alpha) end

---@param text string|number
function ImGui.Text(text) end

---@param color Color
---@param text string|number
function ImGui.TextColored(color, text) end

---@param text string|number
function ImGui.TextWrapped(text) end

---@param text string|number
function ImGui.TextDisabled(text) end

---@param label string
---@param text string|number
function ImGui.LabelText(label, text) end

---@param text string|number
function ImGui.BulletText(text) end

function ImGui.Bullet() end

---@param label string
---@param w? number
---@param h? number
---@return boolean clicked
function ImGui.Button(label, w, h) end

---@param label string
---@return boolean clicked
function ImGui.SmallButton(label) end

---@param id string
---@param w number
---@param h number
---@return boolean clicked
function ImGui.InvisibleButton(id, w, h) end

---@param id string
---@param dir integer ImGui.Dir
---@return boolean clicked
function ImGui.ArrowButton(id, dir) end

---@param label string
---@param value boolean
---@return boolean value
---@return boolean changed
function ImGui.Checkbox(label, value) end

---`RadioButton(label, active)` returns clicked; `RadioButton(label, value, choice)` returns value, changed.
---@param label string
---@param value boolean|integer
---@param choice? integer
---@return boolean|integer
---@return boolean? changed
function ImGui.RadioButton(label, value, choice) end

---@param fraction number
---@param w? number
---@param h? number
---@param overlay? string
function ImGui.ProgressBar(fraction, w, h, overlay) end

---`Selectable(label)` returns clicked; with `selected` it returns selected, clicked.
---@param label string
---@param selected? boolean
---@param flags? integer ImGui.SelectableFlags
---@param w? number
---@param h? number
---@return boolean
---@return boolean? clicked
function ImGui.Selectable(label, selected, flags, w, h) end

---@param label string
---@param value number
---@param min number
---@param max number
---@param format? string
---@param flags? integer ImGui.SliderFlags
---@return number value
---@return boolean changed
function ImGui.SliderFloat(label, value, min, max, format, flags) end

---@param label string
---@param value integer
---@param min integer
---@param max integer
---@param format? string
---@param flags? integer ImGui.SliderFlags
---@return integer value
---@return boolean changed
function ImGui.SliderInt(label, value, min, max, format, flags) end

---@param label string
---@param value number
---@param speed? number
---@param min? number
---@param max? number
---@param format? string
---@param flags? integer ImGui.SliderFlags
---@return number value
---@return boolean changed
function ImGui.DragFloat(label, value, speed, min, max, format, flags) end

---@param label string
---@param value integer
---@param speed? number
---@param min? integer
---@param max? integer
---@param format? string
---@param flags? integer ImGui.SliderFlags
---@return integer value
---@return boolean changed
function ImGui.DragInt(label, value, speed, min, max, format, flags) end

---@param label string
---@param value integer
---@param step? integer
---@param stepFast? integer
---@param flags? integer ImGui.InputTextFlags
---@return integer value
---@return boolean changed
function ImGui.InputInt(label, value, step, stepFast, flags) end

---@param label string
---@param value number
---@param step? number
---@param stepFast? number
---@param format? string
---@param flags? integer ImGui.InputTextFlags
---@return number value
---@return boolean changed
function ImGui.InputFloat(label, value, step, stepFast, format, flags) end

---@param label string
---@param text string
---@param flags? integer ImGui.InputTextFlags
---@return string text
---@return boolean changed
function ImGui.InputText(label, text, flags) end

---@param label string
---@param text string
---@param w? number
---@param h? number
---@param flags? integer ImGui.InputTextFlags
---@return string text
---@return boolean changed
function ImGui.InputTextMultiline(label, text, w, h, flags) end

---@param label string
---@param hint string
---@param text string
---@param flags? integer ImGui.InputTextFlags
---@return string text
---@return boolean changed
function ImGui.InputTextWithHint(label, hint, text, flags) end

---@param label string
---@param index integer 1-based
---@param items string[]
---@param heightInItems? integer
---@return integer index
---@return boolean changed
function ImGui.Combo(label, index, items, heightInItems) end

---@param label string
---@param preview? string
---@param flags? integer ImGui.ComboFlags
---@return boolean open
function ImGui.BeginCombo(label, preview, flags) end

function ImGui.EndCombo() end

---@param label string
---@param index integer 1-based
---@param items string[]
---@param heightInItems? integer
---@return integer index
---@return boolean changed
function ImGui.ListBox(label, index, items, heightInItems) end

---@param label string
---@param w? number
---@param h? number
---@return boolean open
function ImGui.BeginListBox(label, w, h) end

function ImGui.EndListBox() end

---@param label string
---@param color Color
---@param flags? integer ImGui.ColorEditFlags
---@return Color color
---@return boolean changed
function ImGui.ColorEdit3(label, color, flags) end

---@param label string
---@param color Color
---@param flags? integer ImGui.ColorEditFlags
---@return Color color
---@return boolean changed
function ImGui.ColorEdit4(label, color, flags) end

---@param label string
---@param flags? integer ImGui.TreeNodeFlags
---@return boolean open
function ImGui.TreeNode(label, flags) end

function ImGui.TreePop() end

---@param label string
---@param flags? integer ImGui.TreeNodeFlags
---@return boolean open
function ImGui.CollapsingHeader(label, flags) end

---@param open boolean
---@param cond? integer ImGui.Cond
function ImGui.SetNextItemOpen(open, cond) end

---@param w number
function ImGui.SetNextItemWidth(w) end

---@param id string
---@param flags? integer ImGui.TabBarFlags
---@return boolean open
function ImGui.BeginTabBar(id, flags) end

function ImGui.EndTabBar() end

---@param label string
---@param open? boolean
---@param flags? integer ImGui.TabItemFlags
---@return boolean selected
---@return boolean open
function ImGui.BeginTabItem(label, open, flags) end

function ImGui.EndTabItem() end

---@param id string
---@param columns integer 1 to 64
---@param flags? integer ImGui.TableFlags
---@param outerW? number
---@param outerH? number
---@param innerWidth? number
---@return boolean open
function ImGui.BeginTable(id, columns, flags, outerW, outerH, innerWidth) end

function ImGui.EndTable() end

---@param flags? integer ImGui.TableRowFlags
---@param minHeight? number
function ImGui.TableNextRow(flags, minHeight) end

---@return boolean
function ImGui.TableNextColumn() end

---@param column integer 0-based
---@return boolean
function ImGui.TableSetColumnIndex(column) end

---@param label string
---@param flags? integer ImGui.TableColumnFlags
---@param widthOrWeight? number
function ImGui.TableSetupColumn(label, flags, widthOrWeight) end

---@param columns integer
---@param rows integer
function ImGui.TableSetupScrollFreeze(columns, rows) end

function ImGui.TableHeadersRow() end

---@return boolean open
function ImGui.BeginMenuBar() end

function ImGui.EndMenuBar() end

---@return boolean open
function ImGui.BeginMainMenuBar() end

function ImGui.EndMainMenuBar() end

---@param label string
---@param enabled? boolean
---@return boolean open
function ImGui.BeginMenu(label, enabled) end

function ImGui.EndMenu() end

---With a boolean `selected` it returns selected, clicked; otherwise clicked.
---@param label string
---@param shortcut? string
---@param selected? boolean
---@param enabled? boolean
---@return boolean
---@return boolean? clicked
function ImGui.MenuItem(label, shortcut, selected, enabled) end

---@param id string
---@param flags? integer ImGui.PopupFlags
function ImGui.OpenPopup(id, flags) end

---@param id string
---@param flags? integer ImGui.WindowFlags
---@return boolean open
function ImGui.BeginPopup(id, flags) end

---@param name string
---@param open? boolean
---@param flags? integer ImGui.WindowFlags
---@return boolean visible
---@return boolean open
function ImGui.BeginPopupModal(name, open, flags) end

---@param id string
---@param flags? integer ImGui.PopupFlags
---@return boolean open
function ImGui.BeginPopupContextItem(id, flags) end

---@param id? string
---@param flags? integer ImGui.PopupFlags
---@return boolean open
function ImGui.BeginPopupContextWindow(id, flags) end

function ImGui.EndPopup() end

function ImGui.CloseCurrentPopup() end

---@param id string
---@return boolean
function ImGui.IsPopupOpen(id) end

function ImGui.BeginTooltip() end

function ImGui.EndTooltip() end

---@param text string|number
function ImGui.SetTooltip(text) end

function ImGui.Separator() end

---@param offset? number
---@param spacing? number
function ImGui.SameLine(offset, spacing) end

function ImGui.NewLine() end

function ImGui.Spacing() end

---@param w number
---@param h number
function ImGui.Dummy(w, h) end

---@param w? number
function ImGui.Indent(w) end

---@param w? number
function ImGui.Unindent(w) end

function ImGui.AlignTextToFramePadding() end

---@param x number
---@param y number
function ImGui.SetCursorPos(x, y) end

---@return number x
---@return number y
function ImGui.GetCursorPos() end

---@return number x
---@return number y
function ImGui.GetCursorScreenPos() end

---@return number w
---@return number h
function ImGui.GetContentRegionAvail() end

function ImGui.BeginGroup() end

function ImGui.EndGroup() end

---@param disabled? boolean
function ImGui.BeginDisabled(disabled) end

function ImGui.EndDisabled() end

---@param w number
function ImGui.PushItemWidth(w) end

function ImGui.PopItemWidth() end

---@param x? number
function ImGui.PushTextWrapPos(x) end

function ImGui.PopTextWrapPos() end

---@param index integer ImGui.Col
---@param color Color
function ImGui.PushStyleColor(index, color) end

---@param count? integer
function ImGui.PopStyleColor(count) end

---@param index integer ImGui.StyleVar
---@param x number
---@param y? number for the pair variables
function ImGui.PushStyleVar(index, x, y) end

---@param count? integer
function ImGui.PopStyleVar(count) end

---@param id string|number
function ImGui.PushID(id) end

function ImGui.PopID() end

---@param flags? integer ImGui.HoveredFlags
---@return boolean
function ImGui.IsItemHovered(flags) end

---@return boolean
function ImGui.IsItemActive() end

---@return boolean
function ImGui.IsItemFocused() end

---@return boolean
function ImGui.IsItemVisible() end

---@param button? integer ImGui.MouseButton
---@return boolean
function ImGui.IsItemClicked(button) end

---@return number x
---@return number y
function ImGui.GetItemRectMin() end

---@return number x
---@return number y
function ImGui.GetItemRectMax() end

---@return number w
---@return number h
function ImGui.GetItemRectSize() end

---@param flags? integer ImGui.HoveredFlags
---@return boolean
function ImGui.IsWindowHovered(flags) end

---@param flags? integer ImGui.FocusedFlags
---@return boolean
function ImGui.IsWindowFocused(flags) end

---@return number x
---@return number y
function ImGui.GetWindowPos() end

---@return number w
---@return number h
function ImGui.GetWindowSize() end

---@param text string
---@param wrapWidth? number
---@return number w
---@return number h
function ImGui.CalcTextSize(text, wrapWidth) end

---@return number w
---@return number h
function ImGui.GetDisplaySize() end

---@return number
function ImGui.GetTextLineHeight() end

---@return number
function ImGui.GetFrameHeight() end

---@param label string
---@param values number[]
---@param overlay? string
---@param scaleMin? number
---@param scaleMax? number
---@param w? number
---@param h? number
function ImGui.PlotLines(label, values, overlay, scaleMin, scaleMax, w, h) end

---@param label string
---@param values number[]
---@param overlay? string
---@param scaleMin? number
---@param scaleMax? number
---@param w? number
---@param h? number
function ImGui.PlotHistogram(label, values, overlay, scaleMin, scaleMax, w, h) end

---@class DrawList
local DrawList = {}

---@param x1 number
---@param y1 number
---@param x2 number
---@param y2 number
---@param color Color
---@param thickness? number
function DrawList:AddLine(x1, y1, x2, y2, color, thickness) end

---@param x1 number
---@param y1 number
---@param x2 number
---@param y2 number
---@param color Color
---@param rounding? number
---@param thickness? number
function DrawList:AddRect(x1, y1, x2, y2, color, rounding, thickness) end

---@param x1 number
---@param y1 number
---@param x2 number
---@param y2 number
---@param color Color
---@param rounding? number
function DrawList:AddRectFilled(x1, y1, x2, y2, color, rounding) end

---@param x number
---@param y number
---@param radius number
---@param color Color
---@param segments? integer
---@param thickness? number
function DrawList:AddCircle(x, y, radius, color, segments, thickness) end

---@param x number
---@param y number
---@param radius number
---@param color Color
---@param segments? integer
function DrawList:AddCircleFilled(x, y, radius, color, segments) end

---@param x1 number
---@param y1 number
---@param x2 number
---@param y2 number
---@param x3 number
---@param y3 number
---@param color Color
---@param thickness? number
function DrawList:AddTriangle(x1, y1, x2, y2, x3, y3, color, thickness) end

---@param x1 number
---@param y1 number
---@param x2 number
---@param y2 number
---@param x3 number
---@param y3 number
---@param color Color
function DrawList:AddTriangleFilled(x1, y1, x2, y2, x3, y3, color) end

---@param x number
---@param y number
---@param color Color
---@param text string|number
function DrawList:AddText(x, y, color, text) end

---@param points number[][] {{x, y}, ...}
---@param color Color
---@param closed? boolean
---@param thickness? number
function DrawList:AddPolyline(points, color, closed, thickness) end

---@return DrawList
function ImGui.GetForegroundDrawList() end

---@return DrawList
function ImGui.GetBackgroundDrawList() end

---@return DrawList
function ImGui.GetWindowDrawList() end

---Ask for the keyboard and mouse: the game loses them while this resource asks and draws something.
---@param on boolean
function ImGui.SetInteractive(on) end

---@return boolean
function ImGui.IsInteractive() end

Draw = {}

---@param x1 number
---@param y1 number
---@param x2 number
---@param y2 number
---@param color Color
---@param thickness? number
function Draw.Line(x1, y1, x2, y2, color, thickness) end

---@param x number
---@param y number
---@param w number
---@param h number
---@param color Color
---@param thickness? number
function Draw.Rect(x, y, w, h, color, thickness) end

---@param x number
---@param y number
---@param w number
---@param h number
---@param color Color
function Draw.RectFilled(x, y, w, h, color) end

---@param x number
---@param y number
---@param radius number
---@param color Color
---@param thickness? number
function Draw.Circle(x, y, radius, color, thickness) end

---@param x number
---@param y number
---@param radius number
---@param color Color
function Draw.CircleFilled(x, y, radius, color) end

---@param x number
---@param y number
---@param text string|number
---@param color Color
---@param size? number
---@param flags? integer Draw.TextFlags
function Draw.Text(x, y, text, color, size, flags) end

---The last frame's size in pixels.
---@return number w
---@return number h
function Draw.ScreenSize() end

---@param r integer
---@param g integer
---@param b integer
---@param a? integer
---@return integer
function Draw.Color(r, g, b, a) end

---@param from Point
---@param to Point
---@param color Color
---@param thickness? number
function Draw.Line3D(from, to, color, thickness) end

---@param pos Point
---@param text string|number
---@param color Color
---@param size? number
function Draw.Text3D(pos, text, color, size) end

---@param min Point
---@param max Point
---@param color Color
---@param thickness? number
function Draw.Box3D(min, max, color, thickness) end

---@param entity Entity
---@param color Color
---@param thickness? number
function Draw.BoundingBox(entity, color, thickness) end

---@param pos Point
---@return number? x nil behind the camera
---@return number? y
function Draw.WorldToScreen(pos) end
