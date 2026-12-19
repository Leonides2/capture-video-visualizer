fn main() {
    slint_build::compile("ui/app.slint").expect("no se pudo compilar la UI");

    // Icono del .exe en el Explorador y la barra de tareas.
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("../assets/icons/icon.ico")
        .compile()
        .expect("no se pudo incluir el icono");
}
