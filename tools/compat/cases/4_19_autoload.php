<?php
spl_autoload_register(function ($class) {
    echo $class, "\n";
    if ($class === "Service") { class Service {} }
});
new Service();
new Service();
