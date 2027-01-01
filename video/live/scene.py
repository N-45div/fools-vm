"""The room the session is shown in, and the camera that follows it. Run by Blender 5.3:

    LIVE_WORK=dir blender -b --factory-startup -P video/live/scene.py -- still SECONDS...
    LIVE_WORK=dir blender -b --factory-startup -P video/live/scene.py -- render FROM TO
"""
import math, random, sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import bpy
from mathutils import Matrix, Vector
from cut import END, FPS, WORK

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
random.seed(7)


def material(name, color, rough=0.5, metal=0.0, glow=0.0):
    made = bpy.data.materials.new(name)
    made.use_nodes = True
    node = made.node_tree.nodes["Principled BSDF"]
    node.inputs["Base Color"].default_value = (*color, 1)
    node.inputs["Roughness"].default_value = rough
    node.inputs["Metallic"].default_value = metal
    if glow:
        node.inputs["Emission Color"].default_value = (*color, 1)
        node.inputs["Emission Strength"].default_value = glow
    return made


def box(name, size, at, of, bevel=0.0, parent=None):
    bpy.ops.mesh.primitive_cube_add(size=1, location=at)
    made = bpy.context.object
    made.name, made.scale = name, size
    bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
    if bevel:
        edge = made.modifiers.new("edge", "BEVEL")
        edge.width, edge.segments = bevel, 3
    made.data.materials.append(of)
    if parent:
        made.parent = parent
    return made


black = material("plastic", (0.012, 0.013, 0.016), 0.38)
steel = material("steel", (0.10, 0.11, 0.13), 0.32, 0.9)
desk = material("desk", (0.018, 0.016, 0.016), 0.16)
wall = material("wall", (0.035, 0.04, 0.055), 0.8)
rack = material("rack", (0.012, 0.013, 0.017), 0.45, 0.4)
keycap = material("key", (0.035, 0.038, 0.046), 0.5)

# The room.
box("floor", (14, 10, 0.1), (0, 0, -1.05), wall)
box("wall", (14, 0.1, 7), (0, 2.9, 2), wall)
box("desk", (6.4, 2.3, 0.08), (0, -0.35, -0.04), desk, 0.015)
lamps = [material("led-g", (0.1, 1.0, 0.45), glow=5), material("led-b", (0.2, 0.5, 1.0), glow=5),
         material("led-a", (1.0, 0.55, 0.12), glow=4)]
for side in (-1, 1):
    for stack in range(2):
        x = side * (2.35 + stack * 1.45)
        box("rack", (1.3, 0.7, 4.4), (x, 2.3, 1.15), rack, 0.01)
        for unit in range(17):
            z = -0.85 + unit * 0.24
            box("unit", (1.2, 0.03, 0.2), (x, 1.94, z), black, 0.006)
            for lamp in range(random.randint(2, 6)):
                box("led", (0.018, 0.01, 0.018), (x - 0.52 + lamp * 0.055, 1.92, z + 0.04), random.choices(lamps, (6, 3, 1))[0])

# A keyboard.
box("board", (1.16, 0.40, 0.03), (0, -1.12, 0.02), black, 0.01)
for row in range(5):
    for key in range(15):
        if row == 0 and 4 <= key <= 9:
            continue
        box("key", (0.064, 0.064, 0.022), (-0.518 + key * 0.074, -1.268 + row * 0.074, 0.045), keycap, 0.006)
box("space", (0.43, 0.064, 0.022), (-0.037, -1.268, 0.045), keycap, 0.006)


class Screen:
    def __init__(self, film, size, at, yaw, tilt):
        turn = Matrix.Rotation(math.radians(yaw), 4, "Z") @ Matrix.Rotation(math.radians(tilt), 4, "X")
        self.at, self.turn, self.size = Vector(at), turn, size
        self.right, self.up, self.out = (turn @ Vector(v) for v in ((1, 0, 0), (0, 0, 1), (0, -1, 0)))
        frame = box(film, (size[0] + 0.05, 0.05, size[1] + 0.05), (0, 0, 0), black, 0.012)
        frame.matrix_world = Matrix.Translation(self.at - self.out * 0.03) @ turn
        w, h = size[0] / 2, size[1] / 2
        mesh = bpy.data.meshes.new(film + "-glass")
        mesh.from_pydata([(-w, 0, -h), (w, 0, -h), (w, 0, h), (-w, 0, h)], [], [(0, 1, 2, 3)])
        uv = mesh.uv_layers.new()
        for corner, place in enumerate(((0, 0), (1, 0), (1, 1), (0, 1))):
            uv.data[corner].uv = place
        glass = bpy.data.objects.new(film + "-glass", mesh)
        glass.matrix_world = Matrix.Translation(self.at) @ turn
        scene.collection.objects.link(glass)
        made = bpy.data.materials.new(film)
        made.use_nodes = True
        nodes, links = made.node_tree.nodes, made.node_tree.links
        nodes.clear()
        picture = nodes.new("ShaderNodeTexImage")
        picture.image = bpy.data.images.load(str(WORK / f"{film}.mp4"))
        picture.extension = "EXTEND"
        picture.image_user.frame_duration = int(END * FPS)
        picture.image_user.frame_start = 1
        picture.image_user.use_auto_refresh = True
        light, out = nodes.new("ShaderNodeEmission"), nodes.new("ShaderNodeOutputMaterial")
        links.new(picture.outputs["Color"], light.inputs["Color"])
        links.new(light.outputs["Emission"], out.inputs["Surface"])
        mesh.materials.append(made)

    def point(self, x, y):
        """A place on the glass: x and y run from -1 to 1."""
        return self.at + self.right * (x * self.size[0] / 2) + self.up * (y * self.size[1] / 2)

    def pose(self, x, y, width, yaw=0.0, pitch=0.0, lens=40):
        """A camera that looks at (x, y) and has WIDTH of the screen's widths in its picture."""
        away = Matrix.Rotation(math.radians(yaw), 4, self.up) @ Matrix.Rotation(math.radians(pitch), 4, self.right) @ self.out
        reach = width * self.size[0] / 2 / (18 / lens)
        return self.point(x, y) + away * reach, self.point(x, y), lens


shell = Screen("shell", (1.96, 1.1025), (0, -0.25, 0.78), 0, -4)
first = Screen("team-first", (1.68, 1.05), (-1.90, 0.10, 2.02), -20, 6)
copy = Screen("team-copy", (1.68, 1.05), (0, 0.36, 2.06), 0, 6)
rescued = Screen("team-rescued", (1.68, 1.05), (1.90, 0.10, 2.02), 20, 6)
for x, y, top in ((-1.90, 0.22, 1.9), (0, 0.48, 1.95), (1.90, 0.22, 1.9), (0, -0.14, 0.6)):
    bpy.ops.mesh.primitive_cylinder_add(radius=0.035, depth=top, location=(x, y, top / 2))
    bpy.context.object.data.materials.append(steel)
    box("foot", (0.5, 0.3, 0.02), (x, y, 0.01), steel, 0.008)

# The name on the wall, lit at the end.
sign = material("sign", (0.02, 0.02, 0.025), glow=1.0)
glow = sign.node_tree.nodes["Principled BSDF"].inputs["Emission Strength"]
for text, size, z in (("Foolscap", 0.62, 3.42), ("foolscap.dev", 0.25, 3.02)):
    curve = bpy.data.curves.new(text, "FONT")
    curve.body, curve.size, curve.align_x, curve.extrude = text, size, "CENTER", 0.015
    curve.font = bpy.data.fonts.load("C:/Windows/Fonts/segoeuib.ttf")
    curve.materials.append(sign)
    letters = bpy.data.objects.new(text, curve)
    letters.hide_render = True
    letters.keyframe_insert("hide_render", frame=1)
    letters.hide_render = False
    letters.keyframe_insert("hide_render", frame=1 + round(110.4 * FPS))
    for curve_keys in letters.animation_data.action.layers[0].strips[0].channelbag(letters.animation_data.action_slot).fcurves:
        for key in curve_keys.keyframe_points:
            key.interpolation = "CONSTANT"
    letters.location, letters.rotation_euler = (0, 2.8, z), (math.pi / 2, 0, 0)
    scene.collection.objects.link(letters)
for at, strength in ((0, 0.0), (110.4, 0.0), (111.6, 6.0)):
    glow.default_value = strength
    glow.keyframe_insert("default_value", frame=1 + at * FPS)



def lamp(at, toward, size, power, color):
    light = bpy.data.lights.new("lamp", "AREA")
    light.shape, light.size, light.size_y, light.energy, light.color = "RECTANGLE", size[0], size[1], power, color
    made = bpy.data.objects.new("lamp", light)
    made.location = at
    made.rotation_euler = (Vector(toward) - Vector(at)).to_track_quat("-Z", "Y").to_euler()
    scene.collection.objects.link(made)


lamp((0, 1.9, 4.6), (0, 2.9, 1.5), (7, 0.3), 420, (0.35, 0.55, 1.0))
lamp((-4.5, -2.5, 4), (0, 0, 0.5), (1.5, 1.5), 260, (1.0, 0.72, 0.48))
lamp((4.5, -1.5, 4), (0, 0, 0.5), (1.5, 1.5), 220, (0.5, 0.68, 1.0))
lamp((0, -0.5, 0.95), (0, -1.5, 0), (1.9, 0.5), 14, (0.7, 0.8, 1.0))
scene.world = bpy.data.worlds.new("world")
scene.world.use_nodes = True
scene.world.node_tree.nodes["Background"].inputs["Color"].default_value = (0.004, 0.005, 0.009, 1)


def free(at, toward, lens=40):
    return Vector(at), Vector(toward), lens


# The shots: from, until, and where the camera is at each end. Between two shots it flies.
# Reading shots keep the whole screen in frame. width is in screen widths; a team screen is
# taller than 16:9, so it needs about 1.2 to show top and bottom.
SHOTS = [
    (0.0, 2.1, free((0.8, -5.8, 2.35), (0, 0.1, 1.55), 28), free((0.2, -5.4, 2.15), (0, 0.1, 1.5), 30)),
    (3.0, 5.6, shell.pose(0, 0.08, 1.34, -4, -1), shell.pose(0, 0.04, 1.30, -1, 0)),
    (6.6, 11.2, first.pose(0, 0, 1.28, 16, 3), first.pose(0, 0, 1.22, 4, 0)),
    (12.2, 16.4, first.pose(0, 0, 1.26, -12, -2), first.pose(0, 0, 1.22, -3, 0)),
    (17.4, 20.8, free((-2.4, -4.6, 2.4), (-0.6, 0.1, 1.7), 32), free((-1.2, -4.4, 2.1), (-0.4, 0.1, 1.6), 32)),
    (21.6, 24.4, shell.pose(0, 0.02, 1.34, 3, 1), shell.pose(0, 0.0, 1.30, 1, 0)),
    (25.6, 32.2, free((-2.8, -5.2, 2.5), (-0.4, 0.1, 1.55), 30), free((0.6, -5.0, 2.2), (0, 0.1, 1.5), 30)),
    (33.0, 38.8, shell.pose(0, 0.02, 1.34, -3, -1), shell.pose(0, 0.0, 1.30, -1, 0)),
    (39.6, 42.2, shell.pose(0, 0.0, 1.32, 2, 1), shell.pose(0, -0.02, 1.28, 0, 0)),
    (43.2, 46.0, copy.pose(0, 0, 1.26, 12, 3), copy.pose(0, 0, 1.22, 3, 0)),
    (47.0, 49.0, free((-0.2, -5.4, 2.3), (-0.9, 0.15, 1.9), 32), free((-0.6, -5.2, 2.2), (-0.9, 0.15, 1.9), 32)),
    (49.8, 55.6, shell.pose(0, -0.02, 1.34, -2, 1), shell.pose(0, -0.04, 1.30, 0, 0)),
    (56.4, 58.6, shell.pose(0, -0.06, 1.32, 3, 1), shell.pose(0, -0.08, 1.28, 1, 0)),
    (59.4, 65.8, first.pose(0, 0, 1.26, -10, 2), first.pose(0, 0, 1.22, 4, 0)),
    (66.8, 72.6, free((-1.1, -5.3, 2.35), (-0.9, 0.15, 2.0), 30), free((0.3, -5.2, 2.25), (-0.2, 0.15, 2.0), 30)),
    (73.4, 76.6, shell.pose(0, -0.02, 1.34, -2, 0), shell.pose(0, -0.06, 1.30, 0, 0)),
    (77.4, 82.6, shell.pose(0, -0.08, 1.36, 0, 0), shell.pose(0, -0.12, 1.32, 0, 0)),
    (83.4, 85.6, shell.pose(0, -0.16, 1.34, 0, 0), shell.pose(0, -0.18, 1.30, 0, 0)),
    (86.4, 90.2, shell.pose(0, -0.20, 1.34, 0, 0), shell.pose(0, -0.22, 1.30, 0, 0)),
    (91.2, 96.0, rescued.pose(0, 0, 1.28, -14, 3), rescued.pose(0, 0, 1.22, -3, 0)),
    (97.2, 105.6, free((0.8, -5.8, 2.3), (0, 0.15, 2.0), 28), free((-0.6, -5.6, 2.25), (0, 0.15, 2.0), 28)),
    (111.0, END + 1, free((-0.3, -7.2, 2.5), (0, 0.3, 1.9), 28), free((0.4, -7.6, 2.55), (0, 0.3, 1.85), 28)),
]


def smooth(t):
    return t * t * t * (t * (6 * t - 15) + 10)


def drift(seconds):
    return Vector(tuple(0.006 * (math.sin(seconds * a + b) + 0.5 * math.sin(seconds * 2.3 * a + 2 * b))
                        for a, b in ((0.9, 0.3), (0.7, 1.9), (1.1, 4.0))))


def camera_at(seconds):
    for at, (start, stop, one, two) in enumerate(SHOTS):
        if seconds <= stop:
            break
    if seconds >= start:
        part, lift = (seconds - start) / (stop - start), 0.0
    else:
        one, two = SHOTS[at - 1][3], one
        part = smooth((seconds - SHOTS[at - 1][1]) / (start - SHOTS[at - 1][1]))
        lift = math.sin(math.pi * part) * min(0.5, (one[0] - two[0]).length * 0.18)
    place, target = one[0].lerp(two[0], part), one[1].lerp(two[1], part)
    return place + Vector((0, -lift, 0)) + drift(seconds), target + drift(seconds + 40) * 0.4, one[2] + (two[2] - one[2]) * part


lens = bpy.data.cameras.new("camera")
camera = bpy.data.objects.new("camera", lens)
camera.rotation_mode = "QUATERNION"
scene.collection.objects.link(camera)
scene.camera = camera
lens.sensor_width = 36
lens.dof.use_dof = False
before = None
for frame in range(1, int(END * FPS) + 2):
    place, target, length = camera_at((frame - 1) / FPS)
    turn = (target - place).to_track_quat("-Z", "Y")
    if before and before.dot(turn) < 0:
        turn.negate()
    before = turn
    camera.location, camera.rotation_quaternion = place, turn
    lens.lens, lens.dof.focus_distance = length, (target - place).length
    camera.keyframe_insert("location", frame=frame)
    camera.keyframe_insert("rotation_quaternion", frame=frame)
    lens.keyframe_insert("lens", frame=frame)
    lens.dof.keyframe_insert("focus_distance", frame=frame)

# Said on the picture while the last wait is sped up.
from cut import FAST_FROM, FAST_TO, SPEED
badge = bpy.data.curves.new("badge", "FONT")
badge.body, badge.size, badge.align_x = f"last wait, {SPEED:.1f}x speed", 0.045, "RIGHT"
badge.font = bpy.data.fonts.load("C:/Windows/Fonts/segoeuib.ttf")
badge.materials.append(material("badge", (1.0, 0.86, 0.55), glow=1.4))
note = bpy.data.objects.new("badge", badge)
note.parent = camera
note.location = (0.46, -0.30, -1.15)
scene.collection.objects.link(note)
for frame, hidden in ((1, True), (1 + round(FAST_FROM * FPS), False), (1 + round(FAST_TO * FPS), True)):
    note.hide_render = hidden
    note.keyframe_insert("hide_render", frame=frame)
for curve in note.animation_data.action.layers[0].strips[0].channelbag(note.animation_data.action_slot).fcurves:
    for key in curve.keyframe_points:
        key.interpolation = "CONSTANT"

render = scene.render
render.engine = "BLENDER_EEVEE"
render.resolution_x, render.resolution_y, render.fps = 1920, 1080, FPS
scene.eevee.taa_render_samples = 32
scene.eevee.use_raytracing = True
render.use_motion_blur = True
render.motion_blur_shutter = 0.35
scene.view_settings.view_transform = "Standard"
scene.view_settings.look = "None"
render.image_settings.file_format = "JPEG"
render.image_settings.quality = 96
scene.frame_start, scene.frame_end = 1, int(END * FPS)

what, *numbers = sys.argv[sys.argv.index("--") + 1:]
(WORK / "frames").mkdir(exist_ok=True)
(WORK / "stills").mkdir(exist_ok=True)
if what == "still":
    for seconds in map(float, numbers):
        scene.frame_set(1 + round(seconds * FPS))
        render.filepath = str(WORK / "stills" / f"{seconds:06.2f}.jpg")
        bpy.ops.render.render(write_still=True)
else:
    scene.frame_start, scene.frame_end = (1 + int(float(n) * FPS) for n in numbers)
    scene.frame_end -= 1
    render.filepath = str(WORK / "frames" / "f")
    bpy.ops.render.render(animation=True)
