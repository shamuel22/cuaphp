<?php
// Classes of extensions in namespaces of their own.

namespace Filter;

class FilterException extends \Exception
{
}
class FilterFailedException extends FilterException
{
}

namespace Random;

class RandomError extends \Error
{
}
class BrokenRandomEngineError extends RandomError
{
}
class RandomException extends \Exception
{
}
